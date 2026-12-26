package local.vkprototype.speaker

import org.junit.After
import org.junit.Assert.*
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.Socket
import java.net.URI
import java.nio.ByteBuffer
import java.util.concurrent.CompletableFuture
import java.util.concurrent.TimeUnit

class SpeakerRelayTest {
    private val body = ByteArray(200_000) { (it * 31).toByte() }
    private val lost = CompletableFuture<IOException>()
    private val relay = SpeakerRelay { _, error -> lost.complete(error) }

    @After fun close() = relay.close()

    private fun sound(open: (Long) -> InputStream = { ByteArrayInputStream(body, it.toInt(), body.size) }) = SpeakerSound(body.size.toLong(), open(0), open)

    private fun ask(url: String, range: String? = null) = (URI(url).toURL().openConnection() as HttpURLConnection).apply {
        range?.let { setRequestProperty("Range", it) }
    }

    @Test fun aSpeakerGetsTheSoundWholeAndInParts() {
        val sound = sound()
        val url = relay.offer(sound, "127.0.0.1")
        assertFalse(sound.sent)
        // The first request of a real speaker names more than there is and adds a mark to the address.
        val first = ask("$url?vsid=abc", "bytes=0-10485759")
        assertEquals(206, first.responseCode)
        assertEquals("bytes 0-199999/200000", first.getHeaderField("Content-Range"))
        assertArrayEquals(body, first.inputStream.readBytes())
        assertTrue(sound.sent)
        val part = ask(url, "bytes=150000-150009")
        assertArrayEquals(body.copyOfRange(150_000, 150_010), part.inputStream.readBytes())
        assertArrayEquals(body, ask(url).inputStream.readBytes())
        assertEquals(416, ask(url, "bytes=200000-").responseCode)
    }

    @Test fun nothingElseIsThere() {
        val old = relay.offer(sound(), "127.0.0.1")
        val url = relay.offer(sound(), "127.0.0.1")
        assertEquals(404, ask(old).responseCode)
        assertEquals(404, ask(url.substringBeforeLast('/') + "/").responseCode)
        assertEquals("a file that plays as it is has no list", 404, ask(url.substringBeforeLast('/') + "/list.m3u8").responseCode)
        assertEquals(404, ask(url.dropLast(1)).responseCode)
        // Junk in place of a request ends the talk and nothing more.
        val port = URI(url).port
        Socket("127.0.0.1", port).use { socket ->
            socket.getOutputStream().write("\r\n\r\n".toByteArray())
            assertTrue(String(socket.getInputStream().readBytes()).startsWith("HTTP/1.1 404"))
        }
        Socket("127.0.0.1", port).use { socket ->
            socket.getOutputStream().write("GET ${URI(url).path} HTTP/1.1\r\nRange: bytes=99999999999999999999999-\r\n\r\n".toByteArray())
            assertTrue(String(socket.getInputStream().readBytes(), Charsets.ISO_8859_1).startsWith("HTTP/1.1 200"))
        }
        assertEquals(200, ask(url).responseCode)
        relay.close()
        assertThrows(IOException::class.java) { ask(url).responseCode }
    }

    /** The beginning of a fragmented MP4 and its parts of the given sizes, each a second long. */
    private fun fragmented(vararg sizes: Int, version: Int = 0): ByteArray {
        val index = 32 + (if (version == 0) 0 else 8) + sizes.size * 12
        val file = ByteBuffer.allocate(16 + 24 + index + 8 + sizes.sum())
        fun box(size: Int, type: String) = file.putInt(size).put(type.toByteArray())
        box(16, "ftyp").put(ByteArray(8))
        box(24, "moov").put(ByteArray(16))
        box(index, "sidx").putInt(version shl 24).putInt(1).putInt(44_100)
        // The parts begin eight bytes after the index.
        if (version == 0) file.putInt(0).putInt(8) else file.putLong(0).putLong(8)
        file.putInt(sizes.size)
        sizes.forEach { file.putInt(it).putInt(44_100).putInt(0) }
        while (file.hasRemaining()) file.put((file.position() * 7).toByte())
        return file.array()
    }

    @Test fun aFragmentedMp4IsGivenAsAPlaylistOfItsParts() {
        val file = fragmented(90_000, 70_000, 50_000)
        val opened = mutableListOf<Long>()
        val url = relay.offer(SpeakerSound(file.size.toLong(), ByteArrayInputStream(file)) {
            opened += it
            ByteArrayInputStream(file, it.toInt(), file.size)
        }, "127.0.0.1")
        assertTrue(url, url.endsWith("/list.m3u8"))
        val list = ask("$url?vsid=1", "bytes=0-10485759").inputStream.readBytes().decodeToString().lines()
        assertEquals("#EXT-X-MAP:URI=\"sound.m4a\",BYTERANGE=\"40@0\"", list[5])
        assertEquals(listOf("#EXTINF:1.000000,", "#EXT-X-BYTERANGE:90000@116", "sound.m4a", "#EXTINF:1.000000,", "#EXT-X-BYTERANGE:70000@90116"), list.subList(6, 11))
        assertEquals("#EXT-X-ENDLIST", list[15])

        // As a speaker does: the beginning twice, then part after part.
        val sound = url.replace("list.m3u8", "sound.m4a")
        fun part(from: Int, to: Int) = assertArrayEquals(file.copyOfRange(from, to + 1), ask(sound, "bytes=$from-$to").inputStream.readBytes())
        part(0, 39)
        part(116, 90_115)
        part(0, 39)
        part(90_116, 160_115)
        part(160_116, 210_115)
        assertEquals("the parts in a row are read from one source", emptyList<Long>(), opened)
        part(90_116, 160_115)
        assertEquals(listOf(90_116L), opened)
    }

    @Test fun otherFilesHaveNoPlaylist() {
        assertNotNull(partsPlaylist(fragmented(10, 20, version = 1), "s"))
        assertTrue(partsPlaylist(fragmented(10, 20, version = 1), "s")!!.contains("#EXT-X-BYTERANGE:20@"))
        assertNull(partsPlaylist("ID3 and an MP3 after it".toByteArray(), "s"))
        assertNull(partsPlaylist(ByteArray(0), "s"))
        val plain = fragmented(10)
        "mdat".toByteArray().copyInto(plain, 20)
        assertNull("the audio comes before the index", partsPlaylist(plain, "s"))
        val nested = fragmented(10)
        nested[40 + 32] = 0x80.toByte()
        assertNull("an index of indexes", partsPlaylist(nested, "s"))
        assertNull("an index that is cut off", partsPlaylist(fragmented(10, 20).copyOf(60), "s"))
        val broken = fragmented(10)
        ByteBuffer.wrap(broken).putInt(16, 3)
        assertNull(partsPlaylist(broken, "s"))
    }

    @Test fun aBrokenSourceGoesOnFromItsPlace() {
        var breaks = 2
        val url = relay.offer(sound { from ->
            object : InputStream() {
                val whole = ByteArrayInputStream(body, from.toInt(), body.size)
                var given = 0
                override fun read() = whole.read()
                override fun read(buffer: ByteArray, offset: Int, size: Int): Int {
                    if (given > 70_000 && breaks > 0) {
                        breaks--
                        throw IOException("reset")
                    }
                    return whole.read(buffer, offset, size).also { given += it }
                }
            }
        }, "127.0.0.1")
        assertArrayEquals(body, ask(url).inputStream.readBytes())
        assertEquals(0, breaks)
        assertFalse(lost.isDone)
    }

    @Test fun aDeadSourceIsReported() {
        val url = relay.offer(sound { from -> if (from == 0L) ByteArrayInputStream(body, 0, 1_000) else throw IOException("gone") }, "127.0.0.1")
        assertEquals(1_000, ask(url).inputStream.readBytes().size)
        assertEquals("gone", lost.get(10, TimeUnit.SECONDS).cause?.message)
    }

    @Test fun theOwnAddressIsThatOfTheSameNetwork() {
        fun same(one: String, other: String, prefix: Int) = sameNetwork(InetAddress.getByName(one), InetAddress.getByName(other), prefix)
        assertTrue(same("192.168.1.43", "192.168.1.73", 24))
        assertFalse(same("10.8.0.2", "192.168.1.73", 24))
        assertTrue(same("192.168.1.43", "192.168.200.1", 16))
        assertFalse(same("192.168.1.43", "192.168.1.73", 30))
        assertTrue(ownAddress(InetAddress.getByName("127.0.0.1"))!!.isLoopbackAddress)
        assertThrows(IOException::class.java) { relay.offer(sound(), "203.0.113.7") }
    }
}
