package local.vkprototype.speaker

import java.io.Closeable
import java.io.EOFException
import java.io.IOException
import java.io.InputStream
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.nio.ByteBuffer
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread
import kotlin.math.ceil

/**
 * Audio of [size] bytes for a speaker; [open] gives it from any place, and [first] is open at the beginning already. Each opening
 * is a request to the service, so a stream that has given its part waits for the next one.
 */
internal class SpeakerSound(val size: Long, first: InputStream, private val open: (Long) -> InputStream) : Closeable {
    /** The beginning, which a speaker asks for more than once: enough to know the format and to list the parts of an MP4. */
    val head: ByteArray = read(first, 16).let { if (isMp4(it)) it + read(first, HEAD_BYTES) else it }
    /** The playlist of a fragmented MP4 whose audio has the address [SOUND]; null for other files, which are played as they are. */
    val playlist: String? = partsPlaylist(head, SOUND)
    private var waiting: Pair<Long, InputStream>? = head.size.toLong() to first
    private var closed = false
    /** The speaker has got the last byte. */
    @Volatile var sent = false

    /** The audio from [place] on. */
    fun from(place: Long): InputStream {
        val (at, stream) = take() ?: return open(place)
        try {
            if (place - at in 0..SKIP_BYTES && read(stream, (place - at).toInt()).size.toLong() == place - at) return stream
        } catch (_: IOException) {
            // It has died while it waited.
        }
        stream.close()
        return open(place)
    }

    /** [stream] has been read up to [place]. */
    @Synchronized fun keep(place: Long, stream: InputStream) {
        waiting?.second?.close()
        waiting = (place to stream).takeIf { !closed && place < size }
        if (waiting == null) stream.close()
    }

    @Synchronized private fun take() = waiting.also { waiting = null }

    @Synchronized override fun close() {
        closed = true
        waiting?.second?.close()
        waiting = null
    }

    companion object {
        const val SOUND = "sound.m4a"
        const val LIST = "list.m3u8"
        /** The index of a track of ten hours still fits. */
        private const val HEAD_BYTES = 80 * 1024
        private const val SKIP_BYTES = 64L * 1024
    }
}

private fun isMp4(head: ByteArray) = head.size >= 8 && String(head, 4, 4, Charsets.ISO_8859_1) == "ftyp"

private fun read(input: InputStream, count: Int): ByteArray {
    val bytes = ByteArray(count)
    var size = 0
    while (size < count) size += input.read(bytes, size, count - size).also { if (it < 0) return bytes.copyOf(size) }
    return bytes
}

/**
 * The parts of a fragmented MP4 as a playlist of ranges of the file [name], or null when [head] is the beginning of another file.
 * VK and YouTube give such files. Speakers play them only from the very beginning, and a seek silences them for good, while the
 * same bytes described by a playlist start from any place.
 */
internal fun partsPlaylist(head: ByteArray, name: String): String? {
    if (!isMp4(head)) return null
    val data = ByteBuffer.wrap(head)
    fun long(at: Int) = data.getInt(at).toLong() and 0xFFFFFFFFL
    var at = 0
    while (at + 8 <= head.size) {
        val length = long(at)
        when (String(head, at + 4, 4, Charsets.ISO_8859_1)) {
            "moof", "mdat" -> return null
            "sidx" -> {
                if (at + length > head.size) return null
                val wide = data.get(at + 8).toInt() != 0
                val scale = long(at + 16)
                val counts = at + if (wide) 36 else 28
                val count = data.getShort(counts + 2).toInt() and 0xFFFF
                if (scale == 0L || count == 0 || counts + 4 + count * 12 > at + length) return null
                var place = at + length + if (wide) data.getLong(at + 28) else long(at + 24)
                var longest = 0.0
                val parts = StringBuilder()
                for (part in 0 until count) {
                    val size = long(counts + 4 + part * 12)
                    // The highest bit means another index and not audio.
                    if (size shr 31 != 0L) return null
                    val seconds = long(counts + 8 + part * 12).toDouble() / scale
                    longest = maxOf(longest, seconds)
                    parts.append(String.format(Locale.ROOT, "#EXTINF:%.6f,\n#EXT-X-BYTERANGE:%d@%d\n%s\n", seconds, size, place, name))
                    place += size
                }
                return "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:${ceil(longest).toInt()}\n#EXT-X-MEDIA-SEQUENCE:0\n" +
                    "#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"$name\",BYTERANGE=\"$at@0\"\n$parts#EXT-X-ENDLIST\n"
            }
        }
        if (length < 8 || at + length > Int.MAX_VALUE) return null
        at += length.toInt()
    }
    return null
}

/**
 * Hands the audio over to a speaker in the home network. The links of the services would not all open there: some are signed for
 * the address of this phone or need its way around the blocking, and a download is a file of the app. It also starts a track three
 * times faster than a link to the internet. A sound has an address nobody can guess, and there is nothing else here.
 */
internal class SpeakerRelay(private val log: (String) -> Unit = {}, private val onFailure: (SpeakerSound, IOException) -> Unit) : Closeable {
    private var server: ServerSocket? = null
    private val sounds = ConcurrentHashMap<String, SpeakerSound>()
    private val talks = ConcurrentHashMap.newKeySet<Socket>()

    /** A new link to [sound] for the speaker at [host]; the links given before stop working. */
    @Synchronized fun offer(sound: SpeakerSound, host: String): String {
        val own = ownAddress(InetAddress.getByName(host)) ?: throw IOException("This phone is not in the network of the speaker")
        val open = server?.takeIf { it.inetAddress == own && !it.isClosed } ?: ServerSocket(0, 8, own).also {
            server?.close()
            server = it
            serve(it)
        }
        val name = UUID.randomUUID().toString()
        sounds.clear()
        sounds[name] = sound
        return "http://${own.hostAddress}:${open.localPort}/$name/${if (sound.playlist != null) SpeakerSound.LIST else SpeakerSound.SOUND}"
    }

    @Synchronized override fun close() {
        sounds.clear()
        server?.close()
        server = null
        // A speaker in a pause would hold its connection, and with it that to the service, for hours.
        talks.forEach { it.close() }
    }

    private fun serve(server: ServerSocket) = thread(isDaemon = true, name = "speaker-relay") {
        while (true) {
            val socket = try {
                server.accept()
            } catch (_: IOException) {
                // Android itself ends the sockets of an app when a VPN comes up; the next sound then gets a new server.
                return@thread server.close()
            }
            thread(isDaemon = true, name = "speaker-relay-answer") {
                talks += socket
                try {
                    socket.use(::answer)
                } catch (_: IOException) {
                    // The speaker has gone; it asks again when it wants more.
                } finally {
                    talks -= socket
                }
            }
        }
    }

    private fun answer(socket: Socket) {
        socket.soTimeout = 10_000
        val lines = head(socket.getInputStream())?.split("\r\n") ?: return
        val output = socket.getOutputStream()
        val request = lines[0].split(' ')
        // A speaker adds a mark of its own to the address.
        val path = request.getOrNull(1)?.substringBefore('?')?.split('/').orEmpty()
        val sound = path.getOrNull(1)?.let(sounds::get)?.takeIf { path.size == 3 }
        fun start(status: String, length: Long, vararg more: String) = output.write((listOf("HTTP/1.1 $status",
            "Content-Length: $length", "Accept-Ranges: bytes", "Connection: close") + more).joinToString("\r\n", postfix = "\r\n\r\n").toByteArray())
        val list = sound?.playlist?.takeIf { path[2] == SpeakerSound.LIST }?.toByteArray()
        val whole = request[0] == "GET"
        if (sound == null || !whole && request[0] != "HEAD" || list == null && path[2] != SpeakerSound.SOUND) return start("404 Not Found", 0)
        if (list != null) {
            start("200 OK", list.size.toLong(), "Content-Type: application/vnd.apple.mpegurl")
            if (whole) output.write(list)
            return
        }
        val range = lines.firstNotNullOfOrNull(rangeHeader::matchEntire)?.destructured
        val from = range?.component1()?.toLong() ?: 0
        val to = minOf(range?.component2()?.toLongOrNull() ?: Long.MAX_VALUE, sound.size - 1)
        if (from > to) return start("416 Range Not Satisfiable", 0, "Content-Range: bytes */${sound.size}")
        // The speaker looks at the audio itself and not at its type.
        start(if (range == null) "200 OK" else "206 Partial Content", to - from + 1, "Content-Type: application/octet-stream",
            *listOfNotNull("Content-Range: bytes $from-$to/${sound.size}".takeIf { range != null }).toTypedArray())
        if (whole) try {
            send(sound, from, to) { bytes, offset, count -> output.write(bytes, offset, count) }
        } catch (error: SourceLost) {
            log("the source has broken off: ${error.cause}")
            onFailure(sound, error)
        }
    }

    private class SourceLost(cause: IOException) : IOException(cause)

    /**
     * A source that breaks off is opened again where it stopped, twice in a row at most. It has to be quick: a speaker that hears
     * nothing for four seconds takes it for a failure and may go back to its own music.
     */
    private fun send(sound: SpeakerSound, from: Long, to: Long, write: (ByteArray, Int, Int) -> Unit) {
        var place = from
        if (place < sound.head.size) {
            val count = minOf(sound.head.size.toLong(), to + 1) - place
            write(sound.head, place.toInt(), count.toInt())
            place += count
        }
        val buffer = ByteArray(32_768)
        var failures = 0
        while (place <= to) {
            var input: InputStream? = null
            try {
                input = sound.from(place)
                while (place <= to) {
                    val count = input.read(buffer, 0, minOf(buffer.size.toLong(), to - place + 1).toInt())
                    if (count < 0) throw EOFException()
                    try {
                        write(buffer, 0, count)
                    } catch (_: IOException) {
                        return input.close()
                    }
                    place += count
                    failures = 0
                }
                sound.keep(place, input)
            } catch (error: IOException) {
                input?.close()
                if (++failures > 2) throw SourceLost(error)
                Thread.sleep(500L * failures)
            }
        }
        if (to == sound.size - 1) sound.sent = true
    }

    /** The first lines of a request, or null when it is not one. */
    private fun head(input: InputStream): String? {
        val bytes = ByteArray(8_192)
        var size = 0
        while (size < bytes.size) {
            val count = input.read(bytes, size, bytes.size - size)
            if (count < 0) return null
            size += count
            val text = String(bytes, 0, size, Charsets.ISO_8859_1)
            if ("\r\n\r\n" in text) return text.substringBefore("\r\n\r\n")
        }
        return null
    }
}

private val rangeHeader = Regex("""Range:\s*bytes=(\d{1,18})-(\d{0,18})""", RegexOption.IGNORE_CASE)

/** The address of this device in the network of [other]. The connection to it would not tell: under a VPN that is the VPN's. */
internal fun ownAddress(other: InetAddress): InetAddress? = NetworkInterface.getNetworkInterfaces().asSequence().filter { it.isUp }
    .flatMap { it.interfaceAddresses }.firstOrNull { own ->
        own.address is Inet4Address && own.networkPrefixLength in 1..32 && sameNetwork(own.address, other, own.networkPrefixLength.toInt())
    }?.address

internal fun sameNetwork(one: InetAddress, other: InetAddress, prefix: Int): Boolean {
    fun number(address: InetAddress) = address.address.fold(0L) { sum, byte -> sum shl 8 or (byte.toLong() and 255) }
    return one.address.size == other.address.size && number(one) shr (32 - prefix) == number(other) shr (32 - prefix)
}
