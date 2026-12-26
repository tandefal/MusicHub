//! The speakers of Yandex: their list, the command that makes one play a link, and the track followed by what the speaker says of
//! itself. The rules are those of `YandexSpeaker.kt`; the protocol is not public, and what is known of it is in the plan of Android.

use crate::lyrics::Line;
use crate::model::{Track, items, text};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::Serialize;
use serde_json::{Value, json};
use std::net::Ipv4Addr;

/// A speaker of the Yandex account. The page gets only its name.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Speaker {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub platform: String,
    /// Where it answers in the home network.
    #[serde(skip)]
    pub hosts: Vec<Ipv4Addr>,
    #[serde(skip)]
    pub port: u16,
    /// The certificate it has to show there, in PEM.
    #[serde(skip)]
    pub certificate: String,
}

/// The hub of the smart home, the camera and the earphones of Yandex are in the same list.
const NOT_SPEAKERS: [&str; 3] = ["saturn", "mike", "cherry"];

/// The speakers of the account. Its apps with Alice are listed too, without an address. A speaker whose certificate Yandex does not name
/// is left out: nothing would tell it from another device. The answer also has the private keys of the speakers, so only what is
/// needed is taken out of it, and nobody may keep or print the whole.
pub fn parse_speakers(answer: &Value) -> Vec<Speaker> {
    let speaker = |device: &Value| {
        let network = &device["networkInfo"];
        // The address a speaker has given itself, without a router, may stand first.
        let hosts = items(&network["ip_addresses"]).iter().filter_map(|host| host.as_str()?.parse::<Ipv4Addr>().ok());
        let speaker = Speaker {
            id: text(&device["id"])?,
            name: text(&device["name"]).unwrap_or_else(|| "Колонка".into()),
            platform: text(&device["platform"])?,
            hosts: hosts.filter(|host| !host.is_link_local()).collect(),
            port: network["external_port"].as_u64().and_then(|port| port.try_into().ok()).filter(|port| *port > 0).unwrap_or(1961),
            certificate: device["glagol"]["security"]["server_certificate"].as_str()?.to_owned(),
        };
        let known = !speaker.hosts.is_empty() && !speaker.certificate.is_empty() && !NOT_SPEAKERS.contains(&speaker.platform.as_str());
        known.then_some(speaker)
    };
    items(&answer["devices"]).iter().filter_map(speaker).collect()
}

pub fn command(name: &str) -> Value {
    json!({ "command": name })
}

/// What a speaker takes only as the commands its own cloud gives it for music, packed as protobuf.
fn cloud_command(name: &str, content: &Value) -> Value {
    let mut packed = Vec::new();
    for (number, text) in [(1, name.to_owned()), (2, content.to_string())] {
        packed.push(number << 3 | 2);
        let mut size = text.len();
        while size > 127 {
            packed.push(size as u8 | 128);
            size >>= 7;
        }
        packed.push(size as u8);
        packed.extend(text.as_bytes());
    }
    json!({ "command": "externalCommandBypass", "data": BASE64_STANDARD.encode(packed) })
}

/// Plays the link from the place `at`. `id` comes back in the states of the speaker; a command that repeats the last one letter by letter
/// would be ignored.
pub fn play_command(id: &str, (format, link): (&str, &str), track: &Track, at: u64) -> Value {
    let stream = json!({ "id": id, "url": link, "format": format, "type": "Track", "offset_ms": at });
    let cover = track.cover.as_deref().unwrap_or_default().trim_start_matches("https://");
    let shown = json!({ "title": track.title, "subtitle": track.artist, "art_image_url": cover });
    cloud_command("audio_play", &json!({ "stream": stream, "metadata": shown }))
}

/// The words of the track that plays under the name `id`, line by line in time with the sound. None when they have no times. A speaker
/// without a screen passes them by.
pub fn words_command(id: &str, words: &[Line]) -> Option<Value> {
    // As in the player of the app, a line without words is a pause in the singing.
    let line = |line: &Line| Some(json!({ "offset_milliseconds": line.start?, "text": if line.text.is_empty() { "♪" } else { &line.text } }));
    let lines: Vec<Value> = words.iter().filter_map(line).collect();
    let lyrics = json!({ "id": id, "song_lines": lines, "writers": [], "source": "MusicHub" });
    (!lines.is_empty()).then(|| cloud_command("set_lyrics_directive", &json!({ "name": "set_lyrics", "lyrics": lyrics })))
}

/// Puts the words on the screen in place of the cover or takes them off it.
pub fn show_command(on: bool) -> Value {
    let name = if on { "enable_lyrics" } else { "disable_lyrics" };
    cloud_command(&format!("{name}_directive"), &json!({ "name": name }))
}

/// What a speaker says of itself, about once a second while it plays and in answer to every command. The times are in milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub id: String,
    pub playing: bool,
    /// Stopped in a place it can go on from. At the end of a track, as before its start, it neither plays nor is paused.
    pub paused: bool,
    pub position: u64,
    pub duration: u64,
    pub volume: f64,
}

pub fn parse_state(message: &Value) -> Option<State> {
    let state = message.get("state").filter(|state| state.is_object())?;
    let player = &state["playerState"];
    let time = |value: &Value| (value.as_f64().unwrap_or(0.0) * 1_000.0).round() as u64;
    Some(State {
        id: player["id"].as_str().unwrap_or_default().to_owned(),
        playing: state["playing"] == true,
        paused: player["hasPlay"] == true,
        position: time(&player["progress"]),
        duration: time(&player["duration"]),
        volume: state["volume"].as_f64().unwrap_or(0.0),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Loading,
    Playing,
    Paused,
    Ended,
    Lost,
}

/// How long a speaker may take to begin a track. The checks have no time to wait that long.
pub const LATE: u64 = if cfg!(test) { 3_000 } else { 15_000 };

/// Follows one track on a speaker by its states. The times are those of a clock that only goes forward, in milliseconds.
pub struct Follower {
    pub phase: Phase,
    pub duration: u64,
    /// The name of the last start.
    pub id: String,
    pushed: u64,
    started: bool,
    /// The last known place in the track and when the sound was there.
    place: u64,
    place_at: u64,
    /// Until then the states may still tell of the time before our command.
    pub quiet: u64,
    repeats: u8,
}

impl Follower {
    pub fn new(place: u64, duration: u64) -> Self {
        Self { phase: Phase::Loading, duration, id: String::new(), pushed: 0, started: false, place, place_at: 0, quiet: 0, repeats: 0 }
    }

    /// Where the sound is now.
    pub fn position(&self, now: u64) -> u64 {
        match self.phase {
            Phase::Playing => (self.place + (now - self.place_at)).min(if self.duration > 0 { self.duration } else { u64::MAX }),
            _ => self.place,
        }
    }

    /// The speaker is being told to play the track from the place `from` under the name `id`.
    pub fn push(&mut self, id: String, from: u64, now: u64) {
        *self = Self { id, pushed: now, repeats: self.repeats, ..Self::new(from, self.duration) };
    }

    pub fn pause(&mut self, now: u64) {
        self.place = self.position(now);
        self.quiet = now + 1_500;
        self.phase = Phase::Paused;
    }

    /// Of a track that plays; in a pause the place is a matter of the page.
    pub fn seek(&mut self, to: u64, now: u64) {
        (self.place, self.place_at, self.quiet) = (to, now, now + 1_000);
    }

    pub fn lose(&mut self, now: u64) {
        self.place = self.position(now);
        self.phase = Phase::Lost;
    }

    /// The speaker has not begun the track: it does not know the format or does not reach this computer.
    pub fn late(&self, now: u64) -> bool {
        self.phase == Phase::Loading && now - self.pushed > LATE
    }

    /// The time to ask for states: by itself a speaker tells of the end up to a second late.
    pub fn near_end(&self, now: u64) -> bool {
        self.phase == Phase::Playing && self.duration > 0 && self.duration - self.position(now) < 1_500
    }

    /// Takes a state in. True when the speaker has dropped the track by itself and has to be told of it again.
    pub fn hear(&mut self, state: &State, now: u64) -> bool {
        let over = matches!(self.phase, Phase::Ended | Phase::Lost) || self.phase == Phase::Paused && !state.playing;
        if now < self.quiet || over {
            return false;
        }
        if self.id.is_empty() || state.id != self.id {
            // Before our track starts these are the states of the last one, and in a pause anybody may take the speaker.
            if !self.started || self.phase == Phase::Paused {
                return false;
            }
            self.place = self.position(now);
            self.phase = Phase::Paused;
            // After an answer that took too long a speaker can go back to its own music as soon as the next track has started, and
            // told again it stays with ours. Later than that it is a person who has chosen something else.
            return now - self.pushed < 3_000 && self.again();
        }
        if state.duration > 0 {
            self.duration = state.duration;
        }
        if state.playing || state.paused || self.started {
            self.place = state.position;
        }
        self.place_at = now;
        self.started |= state.playing;
        self.phase = match state {
            State { playing: true, .. } => Phase::Playing,
            State { paused: true, .. } => Phase::Paused,
            _ if !self.started => Phase::Loading,
            _ if self.duration.saturating_sub(self.place) < 5_000 => Phase::Ended,
            _ => Phase::Lost,
        };
        // It has broken off in the middle.
        if self.phase != Phase::Lost || !self.again() {
            return false;
        }
        self.phase = Phase::Loading;
        true
    }

    /// Twice at most: a speaker that keeps dropping the track is left alone.
    fn again(&mut self) -> bool {
        self.repeats += 1;
        self.repeats <= 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Value {
        let device = |id: &str, platform: &str, name: &str, network: Value, certificate: Value| {
            json!({ "id": id, "platform": platform, "name": name, "networkInfo": network,
                "glagol": { "security": { "server_certificate": certificate, "server_private_key": "SECRET" } } })
        };
        json!({ "status": "ok", "devices": [
            device("L1", "yandexmicro", "Лайт", json!({ "ip_addresses": ["169.254.228.138", "192.168.1.73", "fe80::1"], "external_port": 1961 }), "PEM".into()),
            device("T1", "magritte", " ", json!({ "ip_addresses": ["192.168.1.75"] }), "x".into()),
            device("N1", "plain", "Без сертификата", json!({ "ip_addresses": ["192.168.1.5"] }), Value::Null),
            device("H1", "saturn", "Хаб", json!({ "ip_addresses": ["192.168.1.107"] }), "x".into()),
            device("N2", "maps_android", "Приложение Яндекс Карты", Value::Null, "x".into()),
        ] })
    }

    #[test]
    fn only_speakers_that_can_be_reached_and_recognised_are_listed() {
        let speakers = parse_speakers(&list());
        assert_eq!(speakers.iter().map(|speaker| speaker.name.as_str()).collect::<Vec<_>>(), ["Лайт", "Колонка"]);
        assert_eq!((&speakers[0].hosts[..], speakers[1].port), (&[Ipv4Addr::new(192, 168, 1, 73)][..], 1961));
        assert!(parse_speakers(&json!({})).is_empty());
        assert!(!format!("{speakers:?}").contains("SECRET"), "the key of a speaker is not ours to keep");
        assert_eq!(serde_json::to_value(&speakers[0]).unwrap(), json!({ "id": "L1", "name": "Лайт" }), "and the page knows less still");
    }

    /// The name of a packed command and its content.
    fn unpack(command: &Value) -> (String, Value) {
        assert_eq!(command["command"], "externalCommandBypass");
        let bytes = BASE64_STANDARD.decode(command["data"].as_str().unwrap()).unwrap();
        let (name, rest) = bytes[2..].split_at(bytes[1] as usize);
        let head = 2 + rest[1..].iter().position(|byte| *byte < 128).unwrap();
        (String::from_utf8(name.to_vec()).unwrap(), serde_json::from_slice(&rest[head..]).unwrap())
    }

    #[test]
    fn the_words_go_line_by_line_with_their_times() {
        let line = |text: &str, start| Line { text: text.into(), start };
        let words = [line("Без времени", None), line("Раз", Some(1_000)), line("", Some(2_000)), line("Два", Some(65_500))];
        let (name, content) = unpack(&words_command("id1", &words).unwrap());
        assert_eq!((name.as_str(), &content["name"], &content["lyrics"]["id"]), ("set_lyrics_directive", &json!("set_lyrics"), &json!("id1")));
        let timed = |time: u64, text: &str| json!({ "offset_milliseconds": time, "text": text });
        assert_eq!(content["lyrics"]["song_lines"], json!([timed(1_000, "Раз"), timed(2_000, "♪"), timed(65_500, "Два")]));
        assert!(words_command("id1", &words[..1]).is_none() && words_command("id1", &[]).is_none(), "words without times stay in the app");
        assert_eq!(unpack(&show_command(true)), ("enable_lyrics_directive".into(), json!({ "name": "enable_lyrics" })));
        assert_eq!(unpack(&show_command(false)), ("disable_lyrics_directive".into(), json!({ "name": "disable_lyrics" })));
    }

    #[test]
    fn a_link_is_packed_as_the_command_of_the_cloud() {
        let track = Track { title: "Песня «Ы»".into(), artist: "Кто-то".into(), cover: Some("https://avatars.yandex.net/c/400x400".into()), ..Track::default() };
        let command = play_command("id1", ("MP3", "http://192.168.1.43:5000/a"), &track, 61_500);
        assert_eq!(command["command"], "externalCommandBypass");
        let bytes = BASE64_STANDARD.decode(command["data"].as_str().unwrap()).unwrap();
        assert_eq!((bytes[0], bytes[1] as usize, &bytes[2..12], bytes[12]), (10, 10, &b"audio_play"[..], 18));
        // Longer than 127 bytes, the text has a size of two bytes.
        assert_eq!((bytes[13] as usize & 127) | (bytes[14] as usize) << 7, bytes.len() - 15);
        let track: Value = serde_json::from_slice(&bytes[15..]).unwrap();
        assert_eq!((track["stream"]["offset_ms"].as_u64(), track["stream"]["format"].as_str()), (Some(61_500), Some("MP3")));
        assert_eq!((track["metadata"]["title"].as_str(), track["metadata"]["art_image_url"].as_str()), (Some("Песня «Ы»"), Some("avatars.yandex.net/c/400x400")));
    }

    #[test]
    fn a_state_is_read_from_a_message() {
        let message = json!({ "state": { "aliceState": "IDLE", "playing": true, "volume": 0.4,
            "playerState": { "id": "id1", "hasPlay": false, "hasPause": true, "progress": 13.576, "duration": 222.0, "title": "A" } } });
        assert_eq!(parse_state(&message), Some(State { id: "id1".into(), playing: true, paused: false, position: 13_576, duration: 222_000, volume: 0.4 }));
        assert_eq!(parse_state(&json!({ "status": "SUCCESS" })), None);
        assert_eq!(parse_state(&json!({ "state": { "playing": false } })).unwrap().id, "");
    }

    fn plays(id: &str, position: u64) -> State {
        State { id: id.into(), playing: true, paused: false, position, duration: 200_000, volume: 0.5 }
    }

    fn rests(id: &str, position: u64) -> State {
        State { playing: false, ..plays(id, position) }
    }

    /// The states are those a real speaker has given, see the plan of Android.
    #[test]
    fn a_track_is_followed_from_its_start_to_its_end() {
        let mut track = Follower::new(60_000, 200_000);
        track.push("a".into(), 60_000, 1_000);
        assert!(!track.hear(&plays("old", 5_000), 1_100));
        assert!(!track.hear(&State { duration: 0, ..rests("a", 60_000) }, 1_200));
        assert_eq!((track.phase, track.position(1_900)), (Phase::Loading, 60_000));
        track.hear(&plays("a", 60_100), 1_500);
        assert_eq!((track.phase, track.position(2_500)), (Phase::Playing, 61_100));
        assert!(!track.near_end(100_000));
        track.hear(&plays("a", 199_000), 140_000);
        assert!(track.near_end(140_100));
        assert_eq!(track.position(145_000), 200_000, "the place does not run past the end");
        track.hear(&rests("a", 199_400), 141_300);
        assert_eq!(track.phase, Phase::Ended);
    }

    #[test]
    fn a_pause_by_voice_is_not_the_end() {
        let mut track = Follower::new(0, 0);
        track.push("a".into(), 0, 0);
        track.hear(&plays("a", 100), 500);
        track.hear(&State { paused: true, ..rests("a", 13_576) }, 14_000);
        assert_eq!((track.phase, track.position(60_000)), (Phase::Paused, 13_576));
        assert!(!track.hear(&plays("jazz", 1_000), 61_000), "what the speaker plays in the meantime is not ours");
        assert_eq!(track.phase, Phase::Paused);
        track.hear(&plays("a", 13_600), 62_000);
        assert_eq!(track.phase, Phase::Playing, "continued on the speaker itself");
    }

    #[test]
    fn states_from_before_a_command_do_not_undo_it() {
        let mut track = Follower::new(0, 0);
        track.push("a".into(), 0, 0);
        track.hear(&plays("a", 5_000), 5_000);
        track.seek(100_000, 6_000);
        track.hear(&plays("a", 6_100), 6_200);
        assert_eq!(track.position(6_300), 100_300);
        track.hear(&plays("a", 101_000), 7_100);
        track.pause(8_000);
        track.hear(&plays("a", 102_000), 8_300);
        assert_eq!((track.phase, track.position(9_000)), (Phase::Paused, 101_900));
        track.hear(&rests("a", 101_950), 9_600);
        assert_eq!(track.phase, Phase::Paused, "a track paused at its very end does not start the next one");
    }

    #[test]
    fn own_music_of_the_speaker_is_pushed_aside_only_right_after_the_start() {
        let mut track = Follower::new(0, 0);
        track.push("a".into(), 0, 0);
        track.hear(&plays("a", 100), 300);
        assert!(track.hear(&plays("own", 0), 700));
        track.push("b".into(), 400, 800);
        track.hear(&plays("b", 500), 1_100);
        assert_eq!(track.phase, Phase::Playing);
        assert!(!track.hear(&plays("jazz", 0), 30_000), "somebody has asked for other music");
        assert_eq!((track.phase, track.position(40_000)), (Phase::Paused, 29_400));
    }

    #[test]
    fn a_track_that_breaks_off_is_told_again_a_few_times() {
        let mut track = Follower::new(0, 0);
        for turn in 0..2 {
            let now = turn * 10_000;
            track.push(format!("a{turn}"), 50_000, now);
            track.hear(&plays(&format!("a{turn}"), 50_100), now + 300);
            assert!(track.hear(&rests(&format!("a{turn}"), 52_000), now + 2_300));
            assert_eq!(track.position(now + 2_400), 52_000);
        }
        track.push("c".into(), 52_000, 30_000);
        track.hear(&plays("c", 52_100), 30_300);
        assert!(!track.hear(&rests("c", 53_000), 31_300));
        assert_eq!(track.phase, Phase::Lost);
    }

    #[test]
    fn a_track_that_never_starts_is_noticed() {
        let mut track = Follower::new(0, 0);
        track.push("a".into(), 0, 1_000);
        track.hear(&State { duration: 0, ..rests("a", 0) }, 1_500);
        assert!(!track.late(1_000 + LATE) && track.late(1_001 + LATE));
    }
}
