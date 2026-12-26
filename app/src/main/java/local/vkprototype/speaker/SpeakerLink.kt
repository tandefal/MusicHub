package local.vkprototype.speaker

import android.annotation.SuppressLint
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import local.vkprototype.modules.Lyrics
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.net.Proxy
import java.security.cert.CertificateException
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.UUID
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.X509TrustManager
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.roundToInt

/** Yandex has given no pass to the speaker: it is the internet that fails, not the speaker. */
internal class NoSpeakerPass(cause: IOException) : IOException(cause)

/**
 * The talk with a speaker over the home network, for as long as it is the player: tracks come and go, the connection stays.
 * All of it is on the main thread. [pass] asks Yandex for what the speaker wants to see in every message; [wordsOpen] tells
 * whether its screen, if it has one, shows the words in place of the cover.
 */
internal class SpeakerLink(
    context: Context, val speaker: YandexSpeaker, private val pass: suspend () -> String, private val wordsOpen: () -> Boolean,
    private val onLost: () -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private val work = MainScope()
    private val trust = OnlyThis(speaker.certificate)
    private val client = OkHttpClient.Builder().connectTimeout(4, TimeUnit.SECONDS).pingInterval(15, TimeUnit.SECONDS)
        .sslSocketFactory(SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }.socketFactory, trust)
        // The certificate names no address, and it has been compared already.
        .hostnameVerifier { _, _ -> true }
        // The speaker is in the home network, whatever way a VPN has set for the internet.
        .proxy(Proxy.NO_PROXY).build()
    private var token = ""
    private var tokenAt = 0L
    private val stale: Boolean get() = SystemClock.elapsedRealtime() - tokenAt > 12 * 3_600_000
    private var host = ""
    private var socket: WebSocket? = null
    val connected: Boolean get() = socket != null
    private var reconnecting: Job? = null
    /** A command; one that starts a track has the name the track gets. */
    private class Command(val body: JSONObject, val starts: String? = null)
    /** The commands the connection was not there for. */
    private val unsent = mutableListOf<Command>()
    /** The name of the last start the speaker has got. */
    private var started = ""
    private var closed = false
    /** The speaker still has to be told to stop. Once only: later it may show a film. */
    private var left = false
    private val leaving = Runnable {
        left = false
        send(speakerCommand("stop"))
    }
    /** The words of the playing track are there, and the screen shows them because it was told to. */
    private var wordsThere = false
    private var wordsShown = false

    /** What plays now listens here. */
    var onState: (SpeakerState) -> Unit = {}
    var onVolume: (Float) -> Unit = {}
    /** From 0 to 1. */
    var volume = 0f
        private set
    private var turnedAt = 0L
    private val relay = SpeakerRelay({ Log.w(TAG, it) }) { sound, error -> main.post { onSoundLost(sound, error) } }
    var onSoundLost: (SpeakerSound, IOException) -> Unit = { _, _ -> }

    // The next track has to start with the screen off, and the speaker reads the audio from this phone.
    @Suppress("DEPRECATION")
    private val wifi = context.applicationContext.getSystemService(WifiManager::class.java)
        .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "MusicHub:speaker").apply { setReferenceCounted(false) }
    private val cpu = context.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "MusicHub:speaker").apply { setReferenceCounted(false) }

    /** Yandex makes the certificate of every speaker itself, so the one it names in the account is all there is to trust. */
    @SuppressLint("CustomX509TrustManager")
    private class OnlyThis(pem: String) : X509TrustManager {
        private val certificate = CertificateFactory.getInstance("X.509").generateCertificate(pem.trim().byteInputStream())

        override fun checkServerTrusted(chain: Array<X509Certificate>, authType: String) {
            if (chain.firstOrNull() != certificate) throw CertificateException("Another device answers at the address of the speaker")
        }

        override fun checkClientTrusted(chain: Array<X509Certificate>, authType: String): Unit = throw CertificateException()
        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
    }

    /**
     * Throws an IOException when the speaker does not answer for [patience] milliseconds, and [NoSpeakerPass] when Yandex does not.
     * A TV whose Wi-Fi sleeps may not hear for many seconds that the phone looks for it, and until then there is «no route to host».
     */
    suspend fun connect(patience: Long = 0) {
        // A pass is good for a day, so a lost connection is made again without Yandex.
        if (token.isEmpty() || stale) try {
            token = pass()
            tokenAt = SystemClock.elapsedRealtime()
        } catch (error: IOException) {
            Log.w(TAG, "no pass to the speaker", error)
            throw NoSpeakerPass(error)
        }
        val from = SystemClock.elapsedRealtime()
        while (true) {
            var failure = IOException("The speaker has no address")
            for (address in speaker.hosts) try {
                suspendCancellableCoroutine { open(address, it) }
                Log.i(TAG, "connected in ${SystemClock.elapsedRealtime() - from} ms")
                host = address
                send(speakerCommand("ping"))
                return
            } catch (error: IOException) {
                Log.w(TAG, "the speaker does not answer: ${error.cause ?: error}")
                failure = error
            }
            // Another device at the address does not turn into the speaker.
            if (failure.cause is CertificateException || SystemClock.elapsedRealtime() - from >= patience) throw failure
            delay(300)
        }
    }

    private fun open(address: String, waiting: CancellableContinuation<Unit>) {
        val opening = client.newWebSocket(Request.Builder().url("https://$address:${speaker.port}/").build(), object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) = toMain {
                if (waiting.isActive) {
                    socket = webSocket
                    waiting.resume(Unit)
                } else webSocket.cancel()
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                val state = try {
                    parseSpeakerState(JSONObject(text))
                } catch (_: JSONException) {
                    null
                } ?: return
                toMain { if (socket === webSocket) heard(state) }
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                toMain { gone(webSocket) }
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = toMain {
                if (waiting.isActive) waiting.resumeWithException(t as? IOException ?: IOException(t)) else gone(webSocket)
            }
        })
        waiting.invokeOnCancellation { opening.cancel() }
    }

    private fun toMain(run: () -> Unit) {
        main.post(run)
    }

    private fun heard(state: SpeakerState) {
        // What has waited for the connection is about our track. Meanwhile somebody may have put a film on, and a stop would end it.
        if (unsent.isNotEmpty()) unsent.filter { it.starts != null || state.id == started }.also { unsent.clear() }.forEach(::send)
        if (state.volume != volume && SystemClock.elapsedRealtime() - turnedAt > 1_000) {
            volume = state.volume
            onVolume(volume)
        }
        onState(state)
    }

    private fun gone(from: WebSocket) {
        if (socket !== from) return
        Log.i(TAG, "the connection is lost")
        socket = null
        // In a pause the phone may sleep, and the speaker is looked for when it is needed again.
        if (cpu.isHeld) find()
    }

    /** The speaker plays on without the talk, so the app has some time to find it again. */
    private fun find() {
        if (closed || reconnecting?.isActive == true) return
        reconnecting = work.launch {
            for (wait in RECONNECT_DELAYS) {
                delay(wait)
                try {
                    return@launch connect()
                } catch (error: CancellationException) {
                    throw error
                } catch (_: Exception) {
                    // The network may be on its way back.
                }
            }
            onLost()
        }
    }

    private fun send(command: JSONObject) = send(Command(command))

    private fun send(command: Command) {
        val message = JSONObject().put("conversationToken", token).put("id", UUID.randomUUID().toString())
            .put("sentTime", System.currentTimeMillis()).put("payload", command.body)
        if (socket?.send(message.toString()) == true) {
            started = command.starts ?: started
            return
        }
        if (command.body.optString("command") != "ping") unsent += command
        find()
    }

    /** Plays [sound] from [positionMs]; the states of it bear the name [id]. */
    fun play(id: String, sound: SpeakerSound, title: String, artist: String, cover: String?, positionMs: Long) {
        main.removeCallbacks(leaving)
        left = false
        unsent.clear()
        awake(true)
        val command = playCommand(id, relay.offer(sound, host), sound.playlist != null, title, artist, cover, positionMs)
        if (stale) {
            // The connection has outlived the pass, and with a new one comes a new pass.
            socket?.close(1000, null)
            socket = null
        }
        send(Command(command, starts = id))
    }

    fun stop() {
        unsent.clear()
        awake(false)
        send(speakerCommand("stop"))
    }

    /** The track is over for the app. The next one mostly follows at once and takes its place without a stop between them. */
    fun leave() {
        left = true
        main.postDelayed(leaving, 1_500)
    }

    fun seek(positionMs: Long) = send(speakerCommand("rewind").put("position", positionMs / 1_000.0))

    fun askState() = send(speakerCommand("ping"))

    /** The words of the track that has begun under the name [id], or null when it has none with times. */
    fun words(id: String, words: Lyrics?) {
        if (words != null) send(wordsCommand(id, words))
        wordsThere = words != null
        showWords()
    }

    /** Puts the words in place of the cover or takes them off. Without a need for either the screen keeps the choice made there by hand. */
    fun showWords() {
        val show = wordsThere && wordsOpen()
        // A track without words must not stand under those of the last one.
        if (show || wordsShown) send(showWordsCommand(show))
        wordsShown = show
    }

    fun turn(level: Float) {
        volume = level.coerceIn(0f, 1f)
        turnedAt = SystemClock.elapsedRealtime()
        send(speakerCommand("setVolume").put("volume", (volume * 100).roundToInt() / 100.0))
    }

    /** Keeps the phone up while music plays there: nothing else on it does. */
    @SuppressLint("WakelockTimeout")
    fun awake(on: Boolean) {
        if (on) {
            wifi.acquire()
            cpu.acquire()
        } else {
            wifi.release()
            cpu.release()
        }
    }

    fun close() {
        closed = true
        main.removeCallbacks(leaving)
        if (left) send(speakerCommand("stop"))
        // What has been sent still goes out.
        socket?.close(1000, null)
        socket = null
        work.cancel()
        relay.close()
        awake(false)
    }
}

private const val TAG = "Speaker"

/** Half a minute in all: a router that restarts takes longer, a phone that changes its network does not. */
private val RECONNECT_DELAYS = longArrayOf(300, 1_000, 3_000, 5_000, 10_000, 10_000)
