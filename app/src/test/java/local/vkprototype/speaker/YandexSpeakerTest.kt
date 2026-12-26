package local.vkprototype.speaker

import local.vkprototype.modules.Lyrics
import local.vkprototype.speaker.SpeakerTrack.Phase
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.util.Base64

class YandexSpeakerTest {
    private val list = """{"status": "ok", "devices": [
        {"id": "L1", "platform": "yandexmicro", "name": "Лайт", "networkInfo": {"ip_addresses": ["169.254.228.138", "192.168.1.73", "fe80::1"], "external_port": 1961},
         "glagol": {"security": {"server_certificate": "-----BEGIN CERTIFICATE-----"}}},
        {"id": "T1", "platform": "magritte", "name": " ", "networkInfo": {"ip_addresses": ["192.168.1.75"]}, "glagol": {"security": {"server_certificate": "x"}}},
        {"id": "N1", "platform": "plain", "name": "Без сертификата", "networkInfo": {"ip_addresses": ["192.168.1.5"]}, "glagol": {"security": {}}},
        {"id": "H1", "platform": "saturn", "name": "Хаб", "networkInfo": {"ip_addresses": ["192.168.1.107"]}, "glagol": {"security": {"server_certificate": "x"}}},
        {"id": "N2", "platform": "maps_android", "name": "Приложение Яндекс Карты", "glagol": {"security": {"server_certificate": "x"}}}]}"""

    @Test fun onlySpeakersThatCanBeReachedAndRecognisedAreListed() {
        val speakers = parseSpeakers(JSONObject(list))
        assertEquals(listOf("Лайт", "Колонка"), speakers.map { it.name })
        assertEquals(listOf("192.168.1.73"), speakers[0].hosts)
        assertEquals(1961, speakers[1].port)
        assertEquals(emptyList<YandexSpeaker>(), parseSpeakers(JSONObject("{}")))
    }

    /** The name and the text of a command of the cloud. */
    private fun unpack(command: JSONObject): Pair<String, JSONObject> {
        assertEquals("externalCommandBypass", command.getString("command"))
        val bytes = Base64.getDecoder().decode(command.getString("data"))
        assertEquals(10, bytes[0].toInt())
        var at = 2 + bytes[1]
        assertEquals(18, bytes[at++].toInt())
        var size = 0
        var shift = 0
        do {
            val part = bytes[at++].toInt()
            size = size or ((part and 127) shl shift)
            shift += 7
        } while (part < 0)
        assertEquals(bytes.size - at, size)
        return String(bytes, 2, bytes[1].toInt()) to JSONObject(String(bytes, at, size))
    }

    @Test fun aLinkIsPackedAsTheCommandOfTheCloud() {
        val (name, track) = unpack(playCommand("id1", "http://192.168.1.43:5000/a", false, "Песня «Ы»", "Кто-то", "https://avatars.yandex.net/c/400x400", 61_500))
        assertEquals("audio_play", name)
        assertEquals(61_500, track.getJSONObject("stream").getLong("offset_ms"))
        assertEquals("MP3", track.getJSONObject("stream").getString("format"))
        assertEquals("Песня «Ы»", track.getJSONObject("metadata").getString("title"))
        assertEquals("avatars.yandex.net/c/400x400", track.getJSONObject("metadata").getString("art_image_url"))
    }

    @Test fun wordsGoLineByLineWithTheirTimes() {
        val (name, payload) = unpack(wordsCommand("id1", Lyrics(listOf(Lyrics.Line("Без времени"), Lyrics.Line("Раз", 1_000), Lyrics.Line("", 2_000), Lyrics.Line("Два", 65_500)))))
        assertEquals("set_lyrics_directive", name)
        val words = payload.getJSONObject("lyrics")
        assertEquals("id1", words.getString("id"))
        val lines = words.getJSONArray("song_lines")
        assertEquals(listOf(1_000L to "Раз", 2_000L to "♪", 65_500L to "Два"),
            (0 until lines.length()).map { lines.getJSONObject(it) }.map { it.getLong("offset_milliseconds") to it.getString("text") })
        assertEquals("enable_lyrics_directive", unpack(showWordsCommand(true)).first)
        assertEquals("disable_lyrics", unpack(showWordsCommand(false)).second.getString("name"))
    }

    @Test fun aStateIsReadFromAMessage() {
        val message = JSONObject("""{"state": {"aliceState": "IDLE", "playing": true, "volume": 0.4,
            "playerState": {"id": "id1", "hasPlay": false, "hasPause": true, "progress": 13.576, "duration": 222.0, "title": "A"}}}""")
        assertEquals(SpeakerState("id1", true, false, 13_576, 222_000, 0.4f), parseSpeakerState(message))
        assertNull(parseSpeakerState(JSONObject("""{"status": "SUCCESS"}""")))
        assertEquals("", parseSpeakerState(JSONObject("""{"state": {"playing": false}}"""))!!.id)
    }

    private fun state(id: String, at: Long, playing: Boolean = true, paused: Boolean = false, of: Long = 200_000) = SpeakerState(id, playing, paused, at, of, 0.5f)

    /** The states are those a real speaker has given, see the plan. */
    @Test fun aTrackIsFollowedFromItsStartToItsEnd() {
        val track = SpeakerTrack(60_000, 200_000)
        track.push("a", 60_000, 1_000)
        assertFalse(track.hear(state("old", 5_000), 1_100))
        assertFalse(track.hear(state("a", 60_000, playing = false, of = 0), 1_200))
        assertEquals(Phase.LOADING, track.phase)
        assertEquals(60_000, track.position(1_900))
        track.hear(state("a", 60_100), 1_500)
        assertEquals(Phase.PLAYING, track.phase)
        assertEquals(61_100, track.position(2_500))
        assertFalse(track.nearEnd(100_000))
        track.hear(state("a", 199_000), 140_000)
        assertTrue(track.nearEnd(140_100))
        assertEquals("the place does not run past the end", 200_000, track.position(145_000))
        track.hear(state("a", 199_400, playing = false), 141_300)
        assertEquals(Phase.ENDED, track.phase)
    }

    @Test fun aPauseByVoiceIsNotTheEnd() {
        val track = SpeakerTrack()
        track.push("a", 0, 0)
        track.hear(state("a", 100), 500)
        track.hear(state("a", 13_576, playing = false, paused = true), 14_000)
        assertEquals(Phase.PAUSED, track.phase)
        assertEquals(13_576, track.position(60_000))
        // What the speaker plays in the meantime is not ours.
        assertFalse(track.hear(state("jazz", 1_000), 61_000))
        assertEquals(Phase.PAUSED, track.phase)
        track.hear(state("a", 13_600), 62_000)
        assertEquals("continued on the speaker itself", Phase.PLAYING, track.phase)
    }

    @Test fun statesFromBeforeACommandDoNotUndoIt() {
        val track = SpeakerTrack()
        track.push("a", 0, 0)
        track.hear(state("a", 5_000), 5_000)
        track.seek(100_000, 6_000)
        track.hear(state("a", 6_100), 6_200)
        assertEquals(100_300, track.position(6_300))
        track.hear(state("a", 101_000), 7_100)
        track.pause(8_000)
        track.hear(state("a", 102_000), 8_300)
        assertEquals(Phase.PAUSED, track.phase)
        assertEquals(101_900, track.position(9_000))
        track.hear(state("a", 101_950, playing = false), 9_600)
        assertEquals("a track paused at its very end does not start the next one", Phase.PAUSED, track.phase)
    }

    @Test fun ownMusicOfTheSpeakerIsPushedAsideOnlyRightAfterTheStart() {
        val track = SpeakerTrack()
        track.push("a", 0, 0)
        track.hear(state("a", 100), 300)
        assertTrue(track.hear(state("own", 0), 700))
        track.push("b", 400, 800)
        track.hear(state("b", 500), 1_100)
        assertEquals(Phase.PLAYING, track.phase)
        assertFalse("somebody has asked for other music", track.hear(state("jazz", 0), 30_000))
        assertEquals(Phase.PAUSED, track.phase)
        assertEquals(29_400, track.position(40_000))
    }

    @Test fun aTrackThatBreaksOffIsToldAgainAFewTimes() {
        val track = SpeakerTrack()
        repeat(2) {
            track.push("a$it", 50_000, it * 10_000L)
            track.hear(state("a$it", 50_100), it * 10_000L + 300)
            assertTrue(track.hear(state("a$it", 52_000, playing = false), it * 10_000L + 2_300))
            assertEquals(52_000, track.position(it * 10_000L + 2_400))
        }
        track.push("c", 52_000, 30_000)
        track.hear(state("c", 52_100), 30_300)
        assertFalse(track.hear(state("c", 53_000, playing = false), 31_300))
        assertEquals(Phase.LOST, track.phase)
    }

    @Test fun aTrackThatNeverStartsIsNoticed() {
        val track = SpeakerTrack()
        track.push("a", 0, 1_000)
        track.hear(state("a", 0, playing = false, of = 0), 8_000)
        assertFalse(track.late(16_000))
        assertTrue(track.late(16_001))
    }
}
