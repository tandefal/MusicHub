package local.vkprototype.speaker

import local.vkprototype.modules.Lyrics
import local.vkprototype.modules.objects
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.util.Base64

/** A speaker of the Yandex account: where it answers in the home network and the certificate it has to show there. */
internal data class YandexSpeaker(
    val id: String, val platform: String, val name: String, val hosts: List<String>, val port: Int, val certificate: String,
)

private val ipv4 = Regex("""\d{1,3}(\.\d{1,3}){3}""")

/** The hub of the smart home, the camera and the earphones of Yandex are in the same list. */
private val notSpeakers = setOf("saturn", "mike", "cherry")

/**
 * The speakers of the account. Its apps with Alice are listed too, without an address. A speaker whose certificate Yandex does
 * not name is left out: nothing would tell it from another device.
 */
internal fun parseSpeakers(answer: JSONObject): List<YandexSpeaker> = answer.optJSONArray("devices").objects().mapNotNull { device ->
    val network = device.optJSONObject("networkInfo")
    val addresses = network?.optJSONArray("ip_addresses")
    // The address a speaker has given itself, without a router, may stand first.
    val hosts = (0 until (addresses?.length() ?: 0)).mapNotNull { addresses?.optString(it) }.filter { ipv4.matches(it) && !it.startsWith("169.254.") }
    val certificate = device.optJSONObject("glagol")?.optJSONObject("security")?.optString("server_certificate").orEmpty()
    YandexSpeaker(device.optString("id"), device.optString("platform"), device.optString("name").trim().ifEmpty { "Колонка" }, hosts,
        network?.optInt("external_port")?.takeIf { it > 0 } ?: 1961, certificate)
        .takeIf { it.id.isNotEmpty() && it.platform.isNotEmpty() && it.platform !in notSpeakers && hosts.isNotEmpty() && certificate.isNotEmpty() }
}

internal fun speakerCommand(name: String): JSONObject = JSONObject().put("command", name)

/** A command of the cloud of Yandex, packed as protobuf: only as such a speaker takes links and words of others. */
private fun cloudCommand(name: String, payload: JSONObject): JSONObject {
    val packed = ByteArrayOutputStream()
    listOf(name, payload.toString()).forEachIndexed { index, text ->
        val bytes = text.toByteArray()
        packed.write((index + 1) shl 3 or 2)
        var size = bytes.size
        while (size > 127) {
            packed.write(size and 127 or 128)
            size = size shr 7
        }
        packed.write(size)
        packed.write(bytes)
    }
    return speakerCommand("externalCommandBypass").put("data", Base64.getEncoder().encodeToString(packed.toByteArray()))
}

/**
 * Plays [url], a file or a playlist ([hls]), from [positionMs]. [id] comes back in the states of the speaker; a command that repeats
 * the last one letter by letter would be ignored.
 */
internal fun playCommand(id: String, url: String, hls: Boolean, title: String, artist: String, cover: String?, positionMs: Long): JSONObject {
    // The speaker finds the codec of a file out by itself, but without a format it knows it drops the command.
    val stream = JSONObject().put("id", id).put("url", url).put("format", if (hls) "HLS" else "MP3").put("type", "Track").put("offset_ms", positionMs)
    val shown = JSONObject().put("title", title).put("subtitle", artist).put("art_image_url", cover.orEmpty().removePrefix("https://"))
    return cloudCommand("audio_play", JSONObject().put("stream", stream).put("metadata", shown))
}

/** The [words] of the track that plays under the name [id], line by line in time with the sound. A speaker without a screen passes them by. */
internal fun wordsCommand(id: String, words: Lyrics): JSONObject {
    val lines = JSONArray()
    // As in the player of the app, a line without words is a pause in the singing.
    for (line in words.lines) if (line.startMs != null) lines.put(JSONObject().put("offset_milliseconds", line.startMs).put("text", line.text.ifEmpty { "♪" }))
    return cloudCommand("set_lyrics_directive", JSONObject().put("name", "set_lyrics")
        .put("lyrics", JSONObject().put("id", id).put("song_lines", lines).put("source", "MusicHub")))
}

/** Puts the words on the screen in place of the cover or takes them off it. */
internal fun showWordsCommand(on: Boolean): JSONObject = (if (on) "enable_lyrics" else "disable_lyrics").let { cloudCommand("${it}_directive", JSONObject().put("name", it)) }

/** What a speaker says of itself, about once a second while it plays and in answer to every command. */
internal data class SpeakerState(
    val id: String, val playing: Boolean,
    /** Stopped in a place it can go on from. At the end of a track, as before its start, it neither plays nor is paused. */
    val paused: Boolean,
    val positionMs: Long, val durationMs: Long, val volume: Float,
)

internal fun parseSpeakerState(message: JSONObject): SpeakerState? {
    val state = message.optJSONObject("state") ?: return null
    val player = state.optJSONObject("playerState") ?: JSONObject()
    return SpeakerState(player.optString("id"), state.optBoolean("playing"), player.optBoolean("hasPlay"),
        (player.optDouble("progress", 0.0) * 1_000).toLong(), (player.optDouble("duration", 0.0) * 1_000).toLong(),
        state.optDouble("volume", 0.0).toFloat())
}

/** Follows one track on a speaker by its states. The times are those of a clock that only goes forward, in milliseconds. */
internal class SpeakerTrack(positionMs: Long = 0, durationMs: Long = 0) {
    enum class Phase { LOADING, PLAYING, PAUSED, ENDED, LOST }

    var phase = Phase.LOADING
        private set
    var durationMs = durationMs
        private set
    private var id = ""
    private var pushedAt = 0L
    private var started = false
    /** The last known place in the track and when the sound was there. */
    private var place = positionMs
    private var placeAt = 0L
    /** Until then the states may still tell of the time before our command. */
    private var quietUntil = 0L
    private var repeats = 0

    /** Where the sound is now. */
    fun position(now: Long): Long =
        if (phase != Phase.PLAYING) place else (place + now - placeAt).coerceAtMost(durationMs.takeIf { it > 0 } ?: Long.MAX_VALUE)

    /** The speaker is being told to play the track from [from] under the name [id]. */
    fun push(id: String, from: Long, now: Long) {
        this.id = id
        pushedAt = now
        started = false
        place = from
        quietUntil = 0
        phase = Phase.LOADING
    }

    fun pause(now: Long) {
        place = position(now)
        quietUntil = now + 1_500
        phase = Phase.PAUSED
    }

    fun seek(to: Long, now: Long) {
        place = to
        placeAt = now
        if (phase == Phase.PLAYING) quietUntil = now + 1_000 else phase = Phase.PAUSED
    }

    fun lose(now: Long) {
        place = position(now)
        phase = Phase.LOST
    }

    /** The speaker cannot be told of the track yet, so the time it has to begin has not started. */
    fun hold(now: Long) {
        pushedAt = now
    }

    /** The speaker has not begun the track: it does not know the format or does not reach this phone. */
    fun late(now: Long): Boolean = phase == Phase.LOADING && now - pushedAt > 15_000

    /** The time to ask for states: by itself a speaker tells of the end up to a second late. */
    fun nearEnd(now: Long): Boolean = phase == Phase.PLAYING && durationMs > 0 && durationMs - position(now) < 1_500

    /** Takes a [state] in. True when the speaker has dropped the track by itself and has to be told of it again. */
    fun hear(state: SpeakerState, now: Long): Boolean {
        if (now < quietUntil || phase == Phase.ENDED || phase == Phase.LOST || phase == Phase.PAUSED && !state.playing) return false
        if (id.isEmpty() || state.id != id) {
            // Before our track starts these are the states of the last one, and in a pause anybody may take the speaker.
            if (!started || phase == Phase.PAUSED) return false
            place = position(now)
            phase = Phase.PAUSED
            // After an answer that took too long a speaker can go back to its own music as soon as the next track has started,
            // and told again it stays with ours. Later than that it is a person who has chosen something else.
            return now - pushedAt < 3_000 && repeats++ < 2
        }
        if (state.durationMs > 0) durationMs = state.durationMs
        if (state.playing || state.paused || started) place = state.positionMs
        placeAt = now
        if (state.playing) started = true
        phase = when {
            state.playing -> Phase.PLAYING
            state.paused -> Phase.PAUSED
            !started -> Phase.LOADING
            durationMs - place < 5_000 -> Phase.ENDED
            else -> Phase.LOST
        }
        // It has broken off in the middle.
        if (phase != Phase.LOST || repeats++ >= 2) return false
        phase = Phase.LOADING
        return true
    }
}
