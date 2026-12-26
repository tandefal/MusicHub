package local.vkprototype.speaker

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import local.vkprototype.modules.Lyrics
import local.vkprototype.speaker.SpeakerTrack.Phase
import java.io.IOException
import java.util.UUID

/**
 * One track on a speaker as a player of Media3, so everything around the player works as on the phone: the queue, the seek bar and
 * the media session. The metadata of the item names the track and its length, [open] opens its audio and [readWords] gets its words.
 */
@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
internal class SpeakerPlayer(private val link: SpeakerLink, readWords: suspend () -> Lyrics?, private var open: suspend () -> SpeakerSound) :
    SimpleBasePlayer(Looper.getMainLooper()) {
    private val handler = Handler(Looper.getMainLooper())
    private val work = MainScope()
    private val done: ListenableFuture<*> = Futures.immediateVoidFuture()
    private var item = MediaItem.EMPTY
    private var track = SpeakerTrack()
    private var sound: SpeakerSound? = null
    private var opening: Job? = null
    /** Read once, when the track has begun; the speaker wants them after each of its starts. */
    private val words = work.async(start = CoroutineStart.LAZY) { readWords() }
    private var prepared = false
    private var play = false
    private var repeats = Player.REPEAT_MODE_OFF
    private var error: PlaybackException? = null
    private var heardAt = 0L
    private val now: Long get() = SystemClock.elapsedRealtime()

    private val watch = object : Runnable {
        override fun run() {
            if (!link.connected) track.hold(now) else if (sound != null && track.late(now)) return fail(IllegalStateException("The speaker has not begun the track"))
            val close = track.phase == Phase.LOADING || track.nearEnd(now)
            // While it plays a speaker speaks every second.
            if (close || now - heardAt > 2_500) link.askState()
            if (track.phase == Phase.LOADING || track.phase == Phase.PLAYING) handler.postDelayed(this, if (close) 150 else 500)
        }
    }

    override fun getState(): State {
        val sent = sound?.sent == true
        val length = track.durationMs.takeIf { it > 0 }
        val state = when {
            !prepared || error != null -> Player.STATE_IDLE
            track.phase == Phase.ENDED -> Player.STATE_ENDED
            track.phase == Phase.LOADING -> Player.STATE_BUFFERING
            else -> Player.STATE_READY
        }
        return State.Builder()
            .setAvailableCommands(Player.Commands.Builder().addAllCommands().build())
            .setPlayWhenReady(play, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
            .setPlaybackState(state)
            .setPlayerError(error)
            .setRepeatMode(repeats)
            .setIsLoading(!sent && state != Player.STATE_IDLE && state != Player.STATE_ENDED)
            .setPlaylist(listOf(MediaItemData.Builder("track").setMediaItem(item).setIsSeekable(true)
                .setDurationUs(length?.times(1_000) ?: C.TIME_UNSET).build()))
            .setContentPositionMs { track.position(now) }
            // What the speaker has got it keeps, and the rest of the app may then save the track from the stream cache.
            .setContentBufferedPositionMs { if (sent && length != null) length else track.position(now) }
            .build()
    }

    override fun handleSetMediaItems(mediaItems: List<MediaItem>, startIndex: Int, startPositionMs: Long): ListenableFuture<*> {
        item = mediaItems.first()
        track = SpeakerTrack(startPositionMs.coerceAtLeast(0), item.mediaMetadata.durationMs ?: 0)
        return done
    }

    override fun handlePrepare(): ListenableFuture<*> {
        prepared = true
        link.onState = ::hear
        link.onSoundLost = { lost, error -> if (lost === sound) fail(error) }
        load()
        return done
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        play = playWhenReady
        when (track.phase) {
            Phase.PLAYING, Phase.LOADING -> if (!playWhenReady) {
                // Before the audio has opened the speaker has not been told a thing.
                if (sound != null) link.stop()
                track.pause(now)
            }
            Phase.PAUSED -> if (playWhenReady) push(track.position(now))
            Phase.ENDED, Phase.LOST -> if (!playWhenReady) link.awake(false)
        }
        return done
    }

    override fun handleSeek(mediaItemIndex: Int, positionMs: Long, seekCommand: Int): ListenableFuture<*> {
        val to = positionMs.coerceAtLeast(0)
        if (track.phase == Phase.LOADING) push(to) else {
            if (track.phase == Phase.PLAYING) link.seek(to)
            track.seek(to, now)
        }
        return done
    }

    override fun handleSetRepeatMode(repeatMode: Int): ListenableFuture<*> {
        repeats = repeatMode
        return done
    }

    override fun handleRelease(): ListenableFuture<*> {
        handler.removeCallbacks(watch)
        work.cancel()
        link.onState = {}
        link.onSoundLost = { _, _ -> }
        if (sound != null && (track.phase == Phase.PLAYING || track.phase == Phase.LOADING)) link.leave()
        closeSound()
        return done
    }

    /** Goes on in the same place with the audio opened anew, after it has broken off. */
    fun restream(open: suspend () -> SpeakerSound) {
        this.open = open
        error = null
        load()
        invalidateState()
    }

    private fun load() {
        opening?.cancel()
        closeSound()
        track.push("", track.position(now), now)
        opening = work.launch {
            try {
                sound = open()
                if (play) push(track.position(now)) else track.pause(now)
                invalidateState()
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                fail(error)
            }
        }
    }

    private fun closeSound() {
        sound?.close()
        sound = null
    }

    /** Tells the speaker to play from [from]. It has no pause for links of others, so going on after one is a new start too. */
    private fun push(from: Long) {
        val id = UUID.randomUUID().toString()
        Log.i(TAG, "${id.take(8)} from $from")
        track.push(id, from, now)
        // Until the audio is open, only the place is noted.
        val sound = sound ?: return
        val shown = item.mediaMetadata
        try {
            link.play(id, sound, shown.title?.toString().orEmpty(), shown.artist?.toString().orEmpty(), shown.artworkUri?.toString(), from)
        } catch (error: IOException) {
            return fail(error)
        }
        startWatch()
    }

    private fun startWatch() {
        handler.removeCallbacks(watch)
        handler.post(watch)
    }

    private fun hear(state: SpeakerState) {
        if (sound == null) return
        heardAt = now
        val before = track.phase
        val again = track.hear(state, now)
        if (track.phase != before) Log.i(TAG, "$before -> ${track.phase} at ${track.position(now)}; the speaker: ${state.id.take(8)} playing=${state.playing} paused=${state.paused} at ${state.positionMs}")
        if (again) return push(track.position(now))
        when (track.phase) {
            Phase.PLAYING -> {
                play = true
                if (before != Phase.PLAYING) tellWords(state.id)
                if (before == Phase.PAUSED) {
                    link.awake(true)
                    startWatch()
                }
            }
            Phase.PAUSED -> if (before != Phase.PAUSED) {
                play = false
                link.awake(false)
            }
            Phase.ENDED -> if (repeats == Player.REPEAT_MODE_ONE) push(0)
            Phase.LOST -> return fail(IllegalStateException("The speaker does not go on with the track"))
            Phase.LOADING -> {}
        }
        invalidateState()
    }

    private fun tellWords(id: String) {
        work.launch {
            val read = try {
                words.await()
            } catch (error: CancellationException) {
                throw error
            } catch (error: Exception) {
                // The music goes on without them.
                Log.w(TAG, "no words", error)
                null
            }
            link.words(id, read?.takeIf { it.synced })
        }
    }

    private fun fail(cause: Exception) {
        Log.w(TAG, "${track.phase} -> LOST at ${track.position(now)}", cause)
        if (track.phase == Phase.PLAYING || track.phase == Phase.LOADING) link.leave()
        track.lose(now)
        error = PlaybackException(cause.message, cause,
            if (cause is IOException) PlaybackException.ERROR_CODE_IO_UNSPECIFIED else PlaybackException.ERROR_CODE_UNSPECIFIED)
        invalidateState()
    }

    private companion object {
        const val TAG = "Speaker"
    }
}
