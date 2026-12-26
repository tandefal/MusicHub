//! The talk with a speaker over the home network for as long as it is the player: tracks come and go, the connection stays. The queue is
//! the page's; here is one track at a time, as in `SpeakerLink.kt` and `SpeakerPlayer.kt` of the Android app. The time is watched here
//! too: the timers of a page that is silent and out of sight run once a minute.

use crate::audio::Sound;
use crate::lyrics::Lyrics;
use crate::model::{Error, Result, Track};
use crate::relay::Relay;
use crate::speaker::{Follower, Phase, Speaker, State, command, parse_state, play_command, show_command, words_command};
use futures_util::{SinkExt, StreamExt, future::BoxFuture};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::async_runtime::{JoinHandle, spawn};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_native_tls::{TlsConnector, TlsStream, native_tls};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};
use uuid::Uuid;
use windows::Win32::System::Power::{ES_SYSTEM_REQUIRED, SetThreadExecutionState};

/// A speaker in the home network answers much sooner.
const ANSWER: Duration = Duration::from_secs(4);
/// How long somebody who has chosen a speaker waits for it. The Wi-Fi of a TV may take many seconds to hear that it is looked for.
const PATIENCE: Duration = Duration::from_secs(12);
/// The way back to a speaker that plays, one try after each. Half a minute in all: a router that restarts takes longer, a computer that
/// changes its network does not.
const WAITS: [u64; 6] = if cfg!(test) { [500; 6] } else { [300, 1_000, 3_000, 5_000, 10_000, 10_000] };
/// The next track mostly follows at once and takes the place of the last one; only without it the speaker is told to stop.
const GAP: u64 = 1_500;

/// Asks Yandex for a pass to the speaker.
pub type Ask = Arc<dyn Fn() -> BoxFuture<'static, Result<String>> + Send + Sync>;
/// Reads the words of a track; without any, whatever the reason, the music goes on.
pub type Read = Box<dyn Fn(Track) -> BoxFuture<'static, Lyrics> + Send>;

/// The speaker wants to see it in every message.
#[derive(Clone)]
struct Pass {
    text: String,
    given: Instant,
}

impl Pass {
    /// It is good for a day, and the app may stay in the tray longer.
    fn fresh(&self) -> bool {
        self.given.elapsed() < Duration::from_secs(12 * 60 * 60)
    }
}

type Socket = WebSocketStream<TlsStream<TcpStream>>;

/// What the page asks of the speaker.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    #[serde(skip)]
    Play(Play),
    /// With the number of the play it is about, as in `Leave`: a play that waits for its sound may come after them.
    Pause(u32),
    /// To the place in milliseconds.
    Seek(u64),
    /// How loud, from 0 to 1.
    Turn(f64),
    /// Whether the player shows the words of the song; the screen of the speaker follows it.
    Words(bool),
    /// The track is over for the page.
    Leave(u32),
}

pub struct Play {
    /// The number the page knows this play by.
    pub turn: u32,
    pub track: Track,
    pub sound: Arc<Sound>,
    pub at: u64,
    /// Hears that the track has begun, or why it has not; nothing at all when another order was faster.
    pub begun: Option<oneshot::Sender<Result<()>>>,
}

/// What the page hears of the speaker.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum News {
    Track { turn: u32, phase: Phase, position: u64, duration: u64 },
    /// Somebody has turned it by voice or on the speaker itself.
    Volume(f64),
    /// It has not answered for half a minute.
    Gone,
}

/// The side of the app in the talk. When it is dropped, the speaker falls silent and the talk is over.
pub struct Talk {
    orders: UnboundedSender<Order>,
    work: JoinHandle<()>,
}

impl Talk {
    /// Fails when the speaker does not answer or Yandex gives no pass to it. Tells how loud the speaker is, too.
    pub async fn open(speaker: Speaker, ask: Ask, read: Read, tell: impl Fn(News) + Send + 'static) -> Result<(Self, f64)> {
        let line = connect(&speaker, &ask, None, PATIENCE).await?;
        // Windows asks the user about a program that begins to listen, so it begins before there is anything to fetch.
        let relay = Relay::open(line.own).await.map_err(|_| silent(&speaker))?;
        let volume = line.state.volume;
        let (orders, inbox) = unbounded_channel();
        let desk = Desk {
            speaker,
            ask,
            read,
            tell: Box::new(tell),
            born: Instant::now(),
            socket: Some(line.socket),
            pass: line.pass,
            heard: 0,
            asked: 0,
            search: None,
            unsent: Vec::new(),
            relay,
            play: None,
            past: 0,
            track: Follower::new(0, 0),
            words: None,
            reading: None,
            open: false,
            shown: false,
            leaving: None,
            volume,
            wanted: None,
            turned: 0,
        };
        Ok((Self { orders, work: spawn(desk.run(inbox)) }, volume))
    }

    pub fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    /// Waits until the speaker has been told to stop.
    pub async fn close(self) {
        drop(self.orders);
        let _ = timeout(Duration::from_secs(1), self.work).await;
    }
}

/// An open connection, the address of this computer in it and what the speaker has said first.
struct Line {
    socket: Socket,
    pass: Pass,
    own: IpAddr,
    state: State,
}

fn silent(speaker: &Speaker) -> Error {
    Error::refusal(format!("Колонка «{}» не отвечает. Проверьте, что она включена, а компьютер в той же сети", speaker.name))
}

/// Tries once, and then again and again until the `patience` ends. With a pass that is `known` a connection that has broken is made
/// again without Yandex.
async fn connect(speaker: &Speaker, ask: &Ask, known: Option<Pass>, patience: Duration) -> Result<Line> {
    let refused = |_| Error::refusal(format!("Яндекс не ответил, без него к колонке «{}» не подключиться. Проверьте интернет и VPN", speaker.name));
    let pass = match known.filter(Pass::fresh) {
        Some(pass) => pass,
        None => Pass { text: ask().await.map_err(refused)?, given: Instant::now() },
    };
    let from = Instant::now();
    loop {
        let mut strangers = 0;
        for host in &speaker.hosts {
            match timeout(ANSWER, greet(speaker, *host, &pass)).await {
                Ok(Ok(Some(line))) => return Ok(line),
                Ok(Ok(None)) => strangers += 1,
                Ok(Err(error)) => eprintln!("speaker: {error}"),
                Err(_) => eprintln!("speaker: no answer"),
            }
        }
        // Another device at the address does not turn into the speaker.
        if strangers == speaker.hosts.len() || from.elapsed() >= patience {
            return Err(silent(speaker));
        }
        sleep(Duration::from_millis(300)).await;
    }
}

/// None when another device answers at the address.
async fn greet(speaker: &Speaker, host: Ipv4Addr, pass: &Pass) -> std::result::Result<Option<Line>, Box<dyn std::error::Error + Send + Sync>> {
    let tcp = TcpStream::connect((host, speaker.port)).await?;
    // The most exact route wins, so under a VPN this is still the card in the home network; on Android it would be the VPN.
    let own = tcp.local_addr()?.ip();
    // Yandex makes the certificate of every speaker itself, so the one it names in the account is all there is to trust.
    let mut tls = native_tls::TlsConnector::builder();
    let tls = tls.danger_accept_invalid_certs(true).danger_accept_invalid_hostnames(true).use_sni(false).build()?;
    let tls = TlsConnector::from(tls).connect(&host.to_string(), tcp).await?;
    let shown = tls.get_ref().peer_certificate()?.ok_or("no certificate")?.to_der()?;
    if shown != native_tls::Certificate::from_pem(speaker.certificate.as_bytes())?.to_der()? {
        return Ok(None);
    }
    let (mut socket, _) = client_async(format!("ws://{host}:{}/", speaker.port), tls).await?;
    socket.send(pack(pass, &command("ping"))).await?;
    while let Some(heard) = socket.next().await {
        if let Some(state) = state_in(&heard?) {
            return Ok(Some(Line { socket, pass: pass.clone(), own, state }));
        }
    }
    Err("the speaker has hung up".into())
}

fn pack(pass: &Pass, command: &Value) -> Message {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_millis() as u64);
    Message::text(json!({ "conversationToken": pass.text, "id": Uuid::new_v4().to_string(), "sentTime": now, "payload": command }).to_string())
}

fn state_in(message: &Message) -> Option<State> {
    parse_state(&serde_json::from_str(message.to_text().ok()?).ok()?)
}

/// The next message, or None when the connection is over. Without a connection there is nothing to wait for.
async fn next(socket: &mut Option<Socket>) -> Option<Message> {
    match socket {
        Some(socket) => socket.next().await?.ok(),
        None => std::future::pending().await,
    }
}

/// What a work in the background brings. Without a work there is nothing to wait for.
async fn done<T>(work: &mut Option<BoxFuture<'static, T>>) -> T {
    match work {
        Some(work) => work.await,
        None => std::future::pending().await,
    }
}

/// The other side of [Talk]: one task, which does everything in turn. Its times are milliseconds since it was `born`.
struct Desk {
    speaker: Speaker,
    ask: Ask,
    read: Read,
    tell: Box<dyn Fn(News) + Send>,
    born: Instant,
    socket: Option<Socket>,
    pass: Pass,
    /// When the speaker has spoken last and when it was asked last.
    heard: u64,
    asked: u64,
    /// Looks for the speaker once the connection has broken. It plays on without the talk, so there is some time for that.
    search: Option<BoxFuture<'static, Option<Line>>>,
    /// The commands there was no connection for.
    unsent: Vec<Value>,
    relay: Relay,
    play: Option<Play>,
    /// The number of the last play the page has paused or left.
    past: u32,
    track: Follower,
    /// The words of the last track that has begun, by its key, and those that are being read.
    words: Option<(String, Lyrics)>,
    reading: Option<BoxFuture<'static, (String, Lyrics)>>,
    /// Whether the player shows the words, and whether the app has put them on the screen of the speaker.
    open: bool,
    shown: bool,
    /// When the speaker has to stop, unless another track comes before.
    leaving: Option<u64>,
    volume: f64,
    /// The level the user has set, until it is sent: a slider moves faster than a speaker follows.
    wanted: Option<f64>,
    turned: u64,
}

impl Desk {
    async fn run(mut self, mut orders: UnboundedReceiver<Order>) {
        let mut clock = interval(Duration::from_millis(150));
        clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                order = orders.recv() => match order {
                    Some(order) => self.obey(order).await,
                    None => return self.close().await,
                },
                message = next(&mut self.socket) => match message {
                    Some(message) => if let Some(state) = state_in(&message) { self.learn(state).await },
                    None => self.hang_up(),
                },
                line = done(&mut self.search) => if !self.go_on(line).await { return },
                words = done(&mut self.reading) => {
                    (self.reading, self.words) = (None, Some(words));
                    self.sing().await;
                }
                Some(sound) = self.relay.failed.recv() => if self.play.as_ref().is_some_and(|play| play.sound.id == sound) { self.fail(None) },
                _ = clock.tick() => self.watch().await,
            }
        }
    }

    fn now(&self) -> u64 {
        self.born.elapsed().as_millis() as u64
    }

    fn busy(&self) -> bool {
        self.play.is_some() && matches!(self.track.phase, Phase::Loading | Phase::Playing)
    }

    async fn obey(&mut self, order: Order) {
        let now = self.now();
        match order {
            Order::Play(play) if play.turn <= self.past => {}
            Order::Play(play) => {
                self.leaving = None;
                self.track = Follower::new(play.at, play.track.duration);
                let at = play.at;
                self.play = Some(play);
                self.push(at).await;
            }
            Order::Pause(turn) => {
                self.past = turn;
                self.track.pause(now);
                if let Some(play) = &mut self.play {
                    play.begun = None;
                }
                self.unsent.clear();
                self.send(command("stop")).await;
                self.report();
            }
            Order::Seek(to) => match self.track.phase {
                _ if !self.busy() => {}
                Phase::Loading => self.push(to).await,
                _ => {
                    self.track.seek(to, now);
                    self.send(json!({ "command": "rewind", "position": to as f64 / 1_000.0 })).await;
                    self.report();
                }
            },
            Order::Words(open) => {
                self.open = open;
                // In a pause the speaker may be showing a film, so then it hears of this only when the music goes on.
                if self.play.is_some() && self.track.phase == Phase::Playing {
                    self.show(open && self.song().is_some()).await;
                }
            }
            Order::Turn(level) => self.wanted = Some((level.clamp(0.0, 1.0) * 100.0).round() / 100.0),
            Order::Leave(turn) => {
                self.past = turn;
                if self.busy() {
                    self.leaving = Some(now + GAP);
                }
                self.play = None;
            }
        }
    }

    /// Tells the speaker to play from the place. It has no pause for links of others, so going on after one is a new start too.
    async fn push(&mut self, from: u64) {
        let Some(play) = &self.play else { return };
        let (id, now) = (Uuid::new_v4().to_string(), self.now());
        self.track.push(id.clone(), from, now);
        // The silence of a pause does not count, and what has waited to be sent is about the time before.
        self.heard = now;
        self.unsent.clear();
        if !self.relay.renew().await {
            // With the address the connection is gone, too.
            return self.hang_up();
        }
        let Ok((format, link)) = self.relay.offer(play.sound.clone()).await else { return self.fail(None) };
        let command = play_command(&id, (format, &link), &play.track, from);
        // Without the connection a new pass comes with a new one.
        self.socket = self.socket.take().filter(|_| self.pass.fresh());
        self.send(command).await;
        self.report();
    }

    /// The command with the words of the track, once they are read and if they have times.
    fn song(&self) -> Option<Value> {
        let key = &self.play.as_ref()?.track.key;
        let (_, words) = self.words.as_ref().filter(|(known, _)| known == key)?;
        words_command(&self.track.id, words)
    }

    /// The track plays under a new name, and the speaker wants its words anew. They are read once.
    async fn sing(&mut self) {
        let Some(play) = self.play.as_ref().filter(|_| self.track.phase == Phase::Playing) else { return };
        let key = play.track.key.clone();
        if self.words.as_ref().is_none_or(|(known, _)| *known != key) {
            let words = (self.read)(play.track.clone());
            self.reading = Some(Box::pin(async move { (key, words.await) }));
            return;
        }
        let song = self.song();
        // A track without words must not stand under those of the last one.
        let show = self.open && song.is_some();
        if let Some(song) = song {
            self.send(song).await;
        }
        self.show(show).await;
    }

    /// Puts the words on the screen. Only what the app itself has put there it takes off again: the rest is the choice of a person.
    async fn show(&mut self, on: bool) {
        if on || self.shown {
            self.shown = on;
            self.send(show_command(on)).await;
        }
    }

    async fn send(&mut self, command: Value) {
        if let Some(socket) = &mut self.socket
            && let Ok(Ok(())) = timeout(ANSWER, socket.send(pack(&self.pass, &command))).await
        {
            return;
        }
        self.socket = None;
        self.unsent.push(command);
        self.look_for();
    }

    fn look_for(&mut self) {
        let (speaker, ask, pass) = (self.speaker.clone(), self.ask.clone(), self.pass.clone());
        self.search.get_or_insert_with(|| {
            Box::pin(async move {
                for wait in WAITS {
                    sleep(Duration::from_millis(wait)).await;
                    if let Ok(line) = connect(&speaker, &ask, Some(pass.clone()), Duration::ZERO).await {
                        return Some(line);
                    }
                }
                None
            })
        });
    }

    /// The connection is over. In a pause the speaker is looked for when it is needed again.
    fn hang_up(&mut self) {
        self.socket = None;
        if self.busy() {
            self.look_for();
        }
    }

    /// Takes up the talk where it has broken off. False when the speaker is gone for good.
    async fn go_on(&mut self, line: Option<Line>) -> bool {
        self.search = None;
        let Some(line) = line else {
            (self.tell)(News::Gone);
            return false;
        };
        if line.own != self.relay.own() {
            match Relay::open(line.own).await {
                Ok(relay) => self.relay = relay,
                Err(_) => {
                    (self.tell)(News::Gone);
                    return false;
                }
            }
        }
        let now = self.now();
        (self.socket, self.pass, self.heard) = (Some(line.socket), line.pass, now);
        let unsent = std::mem::take(&mut self.unsent);
        if self.busy() && self.track.phase == Phase::Loading {
            self.push(self.track.position(now)).await;
        } else if !unsent.is_empty() && line.state.id == self.track.id {
            // It is still about our track, and not about what somebody has chosen meanwhile.
            // Until the commands are obeyed the speaker tells of the time before them.
            self.track.quiet = now + 1_000;
            for command in unsent {
                self.send(command).await;
            }
        }
        self.learn(line.state).await;
        true
    }

    async fn learn(&mut self, state: State) {
        let now = self.now();
        self.heard = now;
        if state.volume != self.volume && now - self.turned > 1_000 {
            self.volume = state.volume;
            (self.tell)(News::Volume(state.volume));
        }
        let before = self.track.phase;
        let Some(play) = &mut self.play else { return };
        if self.track.hear(&state, now) {
            return self.push(self.track.position(now)).await;
        }
        let phase = self.track.phase;
        if phase != Phase::Loading
            && phase != Phase::Lost
            && let Some(begun) = play.begun.take()
        {
            let _ = begun.send(Ok(()));
        }
        if phase == Phase::Playing {
            // The computer itself is silent, and Windows would put it to sleep in the middle of the music.
            // SAFETY: it only starts the idle timer of the system anew.
            unsafe { SetThreadExecutionState(ES_SYSTEM_REQUIRED) };
        }
        match phase {
            Phase::Lost => self.fail(None),
            // In a pause the place belongs to the page: the user may have moved it there.
            Phase::Paused if before == Phase::Paused => {}
            _ => self.report(),
        }
        if phase == Phase::Ended {
            self.play = None;
        } else if phase == Phase::Playing && before != phase {
            self.sing().await;
        }
    }

    async fn watch(&mut self) {
        let now = self.now();
        if self.leaving.is_some_and(|at| now >= at) {
            self.leaving = None;
            self.send(command("stop")).await;
        }
        if self.socket.is_none() {
            return;
        }
        if let Some(level) = self.wanted.take() {
            (self.volume, self.turned) = (level, now);
            self.send(json!({ "command": "setVolume", "volume": level })).await;
        }
        let busy = self.busy();
        if busy && self.track.late(now) {
            return self.fail(Some(match self.relay.fetched() {
                true => Error::fault("Колонка не смогла включить этот трек"),
                // Every other track would meet the same.
                false => Error::refusal("Колонка не может забрать трек с компьютера. Разрешите MusicHub в брандмауэре Windows"),
            }));
        }
        // While it plays a speaker speaks every second. In a pause it is asked now and then, so a connection that has died shows up.
        let (silence, patience) = (now - self.heard, if busy { 2_500 } else { 15_000 });
        if silence > 4 * patience {
            return self.hang_up();
        }
        let close = busy && (self.track.phase == Phase::Loading || self.track.near_end(now));
        if close || silence > patience && now - self.asked >= 500 {
            self.asked = now;
            if let Some(socket) = &mut self.socket
                && !matches!(timeout(ANSWER, socket.send(pack(&self.pass, &command("ping")))).await, Ok(Ok(())))
            {
                self.hang_up();
            }
        }
    }

    /// The speaker does not play the track. Whoever waits for its start hears why; one that has broken off the page opens anew.
    fn fail(&mut self, error: Option<Error>) {
        let now = self.now();
        if self.busy() {
            self.leaving = Some(now + GAP);
        }
        self.track.lose(now);
        match (self.play.as_mut().and_then(|play| play.begun.take()), error) {
            (Some(begun), Some(error)) => drop(begun.send(Err(error))),
            _ => self.report(),
        }
        self.play = None;
    }

    fn report(&self) {
        if let Some(play) = &self.play {
            let (phase, position) = (self.track.phase, self.track.position(self.now()));
            (self.tell)(News::Track { turn: play.turn, phase, position, duration: self.track.duration });
        }
    }

    /// The speaker would play on alone with what it has got.
    async fn close(mut self) {
        if self.busy() || self.leaving.is_some() {
            self.send(command("stop")).await;
        }
        if let Some(mut socket) = self.socket.take() {
            // Windows drops what is still on its way when a connection closes with an answer nobody has read.
            let goodbye = async {
                let _ = socket.close(None).await;
                while let Some(Ok(_)) = socket.next().await {}
            };
            let _ = timeout(Duration::from_millis(500), goodbye).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics;
    use crate::model::Kind;
    use base64::{Engine, prelude::BASE64_STANDARD};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex, MutexGuard};
    use tauri::async_runtime::block_on;
    use tokio::net::TcpListener;
    use tokio::sync::Notify;
    use tokio_native_tls::TlsAcceptor;
    use windows::Win32::Security::Cryptography::{CRYPT_DELETEKEYSET, CryptAcquireContextW, PROV_RSA_FULL};
    use windows::core::{HSTRING, PCWSTR};

    /// So many bytes of a sound last a second on the speaker.
    const SECOND: usize = 16_000;

    /// What the speaker does and what it has been told. The places are in seconds.
    #[derive(Default)]
    struct Inside {
        /// The commands with their content, the questions aside.
        got: Vec<(String, Value)>,
        asked: usize,
        fetched: Vec<usize>,
        talks: usize,
        id: String,
        place: f64,
        /// When the sound was at the place, while it plays.
        since: Option<Instant>,
        length: f64,
        ended: Option<Instant>,
        volume: f64,
        /// It does not fetch the sound, as with a format it does not know.
        deaf: bool,
        /// It goes back to its own music right after the next start.
        stubborn: bool,
        /// It says nothing by itself, or nothing at all.
        quiet: bool,
        mute: bool,
        /// Nobody gets through to it.
        away: bool,
    }

    impl Inside {
        fn at(&self) -> f64 {
            self.place + self.since.map_or(0.0, |since| since.elapsed().as_secs_f64())
        }

        fn play(&mut self, id: &str, place: f64, length: f64) {
            (self.id, self.place, self.length, self.ended) = (id.into(), place, length, None);
            self.since = (length > 0.0).then(Instant::now);
        }

        fn stop(&mut self) {
            (self.place, self.since) = (self.at(), None);
        }

        fn state(&mut self) -> Message {
            if let Some(since) = self.since.filter(|_| self.at() >= self.length) {
                // The moment of the end first: it hangs on the place.
                self.ended = Some(since + Duration::from_secs_f64(self.length - self.place));
                (self.place, self.since) = (self.length - 0.6, None);
            }
            let playing = self.since.is_some();
            let player = json!({ "id": self.id, "progress": self.at(), "duration": self.length, "hasPause": playing,
                "hasPlay": !playing && self.ended.is_none() && self.length > 0.0 });
            Message::text(json!({ "state": { "aliceState": "IDLE", "playing": playing, "volume": self.volume, "playerState": player } }).to_string())
        }
    }

    /// Behaves as the real «Станция Лайт» did on 2026-12-26: the same commands, states and habits.
    #[derive(Clone)]
    struct Fake {
        inside: Arc<Mutex<Inside>>,
        /// Makes it speak at once, or drop the connection.
        speak: Arc<Notify>,
        cut: Arc<Notify>,
        speaker: Speaker,
    }

    impl Fake {
        async fn serve(self, listener: TcpListener, tls: TlsAcceptor) {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                if !self.inside().away {
                    spawn(self.clone().talk(tcp, tls.clone()));
                }
            }
        }

        async fn talk(self, tcp: TcpStream, tls: TlsAcceptor) {
            let Ok(tls) = tls.accept(tcp).await else { return };
            let Ok(mut socket) = tokio_tungstenite::accept_async(tls).await else { return };
            self.inside().talks += 1;
            let mut second = interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    message = socket.next() => match message {
                        Some(Ok(Message::Text(text))) => self.obey(serde_json::from_str(&text).unwrap()),
                        Some(Ok(message)) if !message.is_close() => continue,
                        _ => return self.inside().got.push(("closed".into(), Value::Null)),
                    },
                    _ = self.speak.notified() => {}
                    _ = second.tick() => {
                        let speaker = self.inside();
                        if speaker.quiet || speaker.since.is_none() || speaker.at() >= speaker.length { continue }
                    }
                    _ = self.cut.notified() => return,
                }
                let state = self.inside().state();
                if !self.inside().mute && socket.send(state).await.is_err() {
                    return;
                }
            }
        }

        fn obey(&self, message: Value) {
            assert_eq!(message["conversationToken"], "pass-of-the-speaker");
            let payload = &message["payload"];
            let name = payload["command"].as_str().unwrap();
            let (name, body) = if name == "externalCommandBypass" { unpack(&payload["data"]) } else { (name.to_owned(), payload.clone()) };
            let mut speaker = self.inside();
            match name.as_str() {
                "ping" => return speaker.asked += 1,
                "audio_play" => {
                    let [id, link] = ["id", "url"].map(|part| body["stream"][part].as_str().unwrap().to_owned());
                    speaker.play(&id, body["stream"]["offset_ms"].as_f64().unwrap() / 1_000.0, 0.0);
                    if !speaker.deaf {
                        spawn(self.clone().fetch(id, link));
                    }
                }
                "stop" => speaker.stop(),
                "rewind" => {
                    let (id, length) = (speaker.id.clone(), speaker.length);
                    speaker.play(&id, body["position"].as_f64().unwrap(), length);
                }
                "setVolume" => speaker.volume = body["volume"].as_f64().unwrap(),
                "set_lyrics_directive" | "enable_lyrics_directive" | "disable_lyrics_directive" => {}
                name => panic!("a real speaker would not know {name}"),
            }
            speaker.got.push((name, body));
        }

        async fn fetch(self, id: String, link: String) {
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let Ok(answer) = http.get(format!("{link}?vsid=x")).header("Range", "bytes=0-10485759").send().await else { return };
            let Ok(sound) = answer.bytes().await else { return };
            let stubborn = {
                let mut speaker = self.inside();
                speaker.fetched.push(sound.len());
                if speaker.id == id {
                    let place = speaker.place;
                    speaker.play(&id, place, (sound.len() / SECOND) as f64);
                }
                std::mem::take(&mut speaker.stubborn)
            };
            self.speak.notify_one();
            if stubborn {
                sleep(Duration::from_millis(400)).await;
                self.own("own");
            }
        }

        fn own(&self, name: &str) {
            self.inside().play(name, 0.0, 220.0);
            self.speak.notify_one();
        }

        fn inside(&self) -> MutexGuard<'_, Inside> {
            self.inside.lock().unwrap()
        }

        fn names(&self) -> String {
            self.inside().got.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(" ")
        }

        fn plays(&self) -> Vec<Value> {
            self.inside().got.iter().filter(|(name, _)| name == "audio_play").map(|(_, body)| body.clone()).collect()
        }

        /// Waits until the speaker is as it should be.
        async fn until(&self, what: &str, good: impl Fn(&Inside) -> bool) {
            for _ in 0..400 {
                if good(&self.inside()) {
                    return;
                }
                sleep(Duration::from_millis(50)).await;
            }
            panic!("waited in vain: {what}, but {}", self.names());
        }
    }

    /// The name of the command and its content.
    fn unpack(data: &Value) -> (String, Value) {
        let bytes = BASE64_STANDARD.decode(data.as_str().unwrap()).unwrap();
        let (name, rest) = bytes[2..].split_at(bytes[1] as usize);
        let head = 2 + rest[1..].iter().position(|byte| *byte < 128).unwrap();
        (String::from_utf8(name.to_vec()).unwrap(), serde_json::from_slice(&rest[head..]).unwrap())
    }

    /// Schannel takes the key of a server only out of the profile of the user, so afterwards it has to go from there again.
    struct Station {
        fake: Fake,
        key: String,
        server: JoinHandle<()>,
    }

    impl Drop for Station {
        fn drop(&mut self) {
            self.server.abort();
            // SAFETY: it deletes the key of this name and opens nothing.
            let _ = unsafe { CryptAcquireContextW(&mut 0, &HSTRING::from(&self.key), PCWSTR::null(), PROV_RSA_FULL, CRYPT_DELETEKEYSET) };
        }
    }

    impl std::ops::Deref for Station {
        type Target = Fake;
        fn deref(&self) -> &Fake {
            &self.fake
        }
    }

    /// The certificate of the fake speaker and its key, made anew for every run: a key has no place in a public repository.
    static PAIR: LazyLock<(Vec<u8>, Vec<u8>)> = LazyLock::new(|| {
        let script = "$key = New-Object Security.Cryptography.RSACng 2048
            $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new('CN=speaker', $key, [Security.Cryptography.HashAlgorithmName]::SHA256, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
            $certificate = $request.CreateSelfSigned([DateTimeOffset]::Now.AddDays(-1), [DateTimeOffset]::Now.AddDays(1))
            $all = $key.ExportParameters($true)
            foreach ($part in $certificate.RawData, $all.Modulus, $all.Exponent, $all.D, $all.P, $all.Q, $all.DP, $all.DQ, $all.InverseQ) { [Convert]::ToBase64String($part) }";
        let answer = std::process::Command::new("powershell").args(["-NoProfile", "-Command", script]).output().unwrap();
        let answer = String::from_utf8(answer.stdout).unwrap();
        let mut parts = answer.lines().map(|line| BASE64_STANDARD.decode(line.trim()).unwrap());
        let certificate = parts.next().expect("a certificate");
        // The numbers of the key as PKCS #1, wrapped as PKCS #8.
        let numbers: Vec<u8> = std::iter::once(vec![0]).chain(parts).flat_map(|part| number(&part)).collect();
        let rsa = [0x30, 0x0D, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01, 0x05, 0x00];
        (certificate, der(0x30, &[number(&[0]), rsa.to_vec(), der(4, &der(0x30, &numbers))].concat()))
    });

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let size = (content.len() as u16).to_be_bytes();
        let head = match content.len() {
            0..128 => vec![tag, size[1]],
            128..256 => vec![tag, 0x81, size[1]],
            _ => vec![tag, 0x82, size[0], size[1]],
        };
        [&head, content].concat()
    }

    /// In as few bytes as it needs, but with a zero in front where the top bit would make it negative.
    fn number(bytes: &[u8]) -> Vec<u8> {
        let bytes = &bytes[bytes.iter().take(bytes.len() - 1).take_while(|byte| **byte == 0).count()..];
        der(2, &if bytes[0] > 127 { [&[0], bytes].concat() } else { bytes.to_vec() })
    }

    fn pem(kind: &str, body: &[u8]) -> String {
        format!("-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n", BASE64_STANDARD.encode(body))
    }

    impl Station {
        async fn new() -> Self {
            // native-tls counts the keys to name them.
            static KEYS: Mutex<u32> = Mutex::new(0);
            let certificate = pem("CERTIFICATE", &PAIR.0);
            let (identity, key) = {
                let mut keys = KEYS.lock().unwrap();
                let identity = native_tls::Identity::from_pkcs8(certificate.as_bytes(), pem("PRIVATE KEY", &PAIR.1).as_bytes());
                *keys += 1;
                (identity.unwrap(), format!("native-tls-{}", *keys - 1))
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let speaker = Speaker { id: "L1".into(), name: "Лайт".into(), platform: "yandexmicro".into(), hosts: vec![Ipv4Addr::LOCALHOST], port, certificate };
            let inside = Inside { id: "old".into(), volume: 0.4, ..Inside::default() };
            let fake = Fake { inside: Arc::new(Mutex::new(inside)), speak: Arc::default(), cut: Arc::default(), speaker };
            let server = spawn(fake.clone().serve(listener, native_tls::TlsAcceptor::new(identity).unwrap().into()));
            Self { fake, key, server }
        }
    }

    /// Yandex gives a pass once, and then the internet is gone.
    fn ask() -> Ask {
        let given = AtomicBool::new(false);
        Arc::new(move || {
            let first = !given.swap(true, Ordering::Relaxed);
            Box::pin(async move { if first { Ok("pass-of-the-speaker".to_owned()) } else { Err(Error::fault("no internet")) } })
        })
    }

    /// No track has words.
    fn wordless() -> Read {
        Box::new(|_| Box::pin(async { Vec::new() }))
    }

    /// A talk with the speaker and what the page hears of it.
    async fn call(fake: &Fake) -> (Talk, UnboundedReceiver<News>) {
        call_with(fake, wordless()).await
    }

    async fn call_with(fake: &Fake, read: Read) -> (Talk, UnboundedReceiver<News>) {
        let (tell, news) = unbounded_channel();
        let (talk, volume) = Talk::open(fake.speaker.clone(), ask(), read, move |heard| drop(tell.send(heard))).await.unwrap();
        assert_eq!(volume, 0.4);
        (talk, news)
    }

    /// A sound of so many seconds.
    fn tone(seconds: usize) -> Arc<Sound> {
        Arc::new(Sound::whole(b"ID3".iter().copied().chain(std::iter::repeat(0)).take(seconds * SECOND).collect()))
    }

    /// Waits until the track has begun there, or something else was faster.
    async fn play(talk: &Talk, turn: u32, sound: &Arc<Sound>, at: u64) -> Result<()> {
        let (begun, told) = oneshot::channel();
        let track = Track { key: sound.id.to_string(), title: format!("Трек {turn}"), artist: "Кто-то".into(), ..Track::default() };
        talk.order(Order::Play(Play { turn, track, sound: sound.clone(), at, begun: Some(begun) }));
        timeout(Duration::from_secs(10), told).await.expect("an answer").unwrap_or(Ok(()))
    }

    /// The place of the track once the page hears that it is in the phase.
    async fn hears(news: &mut UnboundedReceiver<News>, wanted: Phase) -> u64 {
        let wait = async {
            loop {
                if let News::Track { phase, position, .. } = news.recv().await.expect("the talk goes on")
                    && phase == wanted
                {
                    return position;
                }
            }
        };
        timeout(Duration::from_secs(12), wait).await.unwrap_or_else(|_| panic!("never {wanted:?}"))
    }

    #[test]
    fn a_track_plays_there_to_its_end_and_the_next_one_follows() {
        block_on(async {
            let station = Station::new().await;
            let (talk, mut news) = call(&station).await;
            let sound = tone(30);
            play(&talk, 1, &sound, 20_500).await.unwrap();
            let first = station.plays().remove(0);
            assert_eq!((first["stream"]["offset_ms"].as_u64(), first["metadata"]["title"].as_str()), (Some(20_500), Some("Трек 1")));
            assert_eq!(station.inside().fetched, [30 * SECOND], "the sound arrives whole");
            assert!((20_500..22_000).contains(&hears(&mut news, Phase::Playing).await));

            talk.order(Order::Pause(1));
            let place = hears(&mut news, Phase::Paused).await;
            station.until("silence", |speaker| speaker.since.is_none()).await;
            play(&talk, 2, &sound, place).await.unwrap();
            let second = station.plays().remove(1);
            assert_eq!(second["stream"]["offset_ms"].as_u64(), Some(place));
            assert_ne!(first["stream"]["id"], second["stream"]["id"], "a command that repeats the last one would be ignored");

            hears(&mut news, Phase::Playing).await;
            talk.order(Order::Seek(28_000));
            assert!((28_000..28_300).contains(&hears(&mut news, Phase::Playing).await), "at once, before the speaker tells of it");
            station.until("moved", |speaker| speaker.at() > 27.9).await;

            hears(&mut news, Phase::Ended).await;
            let late = station.inside().ended.unwrap().elapsed();
            assert!(late < Duration::from_millis(600), "the end is noticed after {late:?}, not when the speaker tells of it by itself");
            talk.order(Order::Leave(2));
            play(&talk, 3, &sound, 0).await.unwrap();
            sleep(Duration::from_millis(GAP + 300)).await;
            assert_eq!(station.names(), "audio_play stop audio_play rewind audio_play", "nothing stops the speaker between the tracks");
            talk.order(Order::Leave(3));
            station.until("no other track has come", |speaker| speaker.since.is_none()).await;
            play(&talk, 3, &sound, 0).await.unwrap();
            assert_eq!(station.plays().len(), 3, "a play the page has left while its sound was opening comes too late");
            play(&talk, 4, &sound, 0).await.unwrap();
            talk.close().await;
            assert!(station.names().ends_with("audio_play stop audio_play stop closed"), "the speaker falls silent with the app: {}", station.names());
        });
    }

    #[test]
    fn what_happens_on_the_speaker_itself_reaches_the_page() {
        block_on(async {
            let station = Station::new().await;
            let (talk, mut news) = call(&station).await;
            for level in [0.1, 0.55, 0.604, 0.7] {
                talk.order(Order::Turn(level));
            }
            station.until("louder", |speaker| speaker.volume == 0.7).await;
            assert!(station.names().matches("setVolume").count() <= 2, "a slider moves faster than a speaker follows");
            sleep(Duration::from_millis(1_200)).await;
            station.inside().volume = 0.2;
            station.speak.notify_one();
            assert_eq!(news.recv().await, Some(News::Volume(0.2)), "and nothing was said of the levels the page has set itself");

            play(&talk, 1, &tone(60), 0).await.unwrap();
            hears(&mut news, Phase::Playing).await;
            sleep(Duration::from_millis(700)).await;
            station.inside().stop();
            station.speak.notify_one();
            let place = hears(&mut news, Phase::Paused).await;
            assert!((600..1_600).contains(&place), "paused by voice at {place}");
            station.own("jazz");
            sleep(Duration::from_millis(300)).await;
            assert!(news.try_recv().is_err(), "other music in a pause is no news");
            play(&talk, 2, &tone(60), place).await.unwrap();
            sleep(Duration::from_millis(3_100)).await;
            station.own("jazz");
            hears(&mut news, Phase::Paused).await;
            sleep(Duration::from_millis(500)).await;
            assert_eq!(station.plays().len(), 2, "the app does not fight for the speaker");
        });
    }

    #[test]
    fn the_words_follow_every_start_and_the_screen_follows_the_player() {
        block_on(async {
            let station = Station::new().await;
            let (song, poem) = (tone(60), tone(60));
            let (timed, reads) = (song.id.to_string(), Arc::new(AtomicUsize::new(0)));
            let count = reads.clone();
            let read: Read = Box::new(move |track| {
                count.fetch_add(1, Ordering::Relaxed);
                let words = lyrics::parse(if track.key == timed { "[00:01.00]Раз\n[00:02.50]Два" } else { "Раз\nДва" });
                Box::pin(async move { words.unwrap() })
            });
            let (talk, mut news) = call_with(&station, read).await;
            let last = |wanted: &'static str| move |speaker: &Inside| speaker.got.last().is_some_and(|(name, _)| name == wanted);
            play(&talk, 1, &song, 0).await.unwrap();
            station.until("the words", last("set_lyrics_directive")).await;
            assert_eq!(station.names(), "audio_play set_lyrics_directive", "the sound first, and the screen stays as somebody has set it");
            let name = |at: usize| station.plays()[at]["stream"]["id"].clone();
            let words = || station.inside().got.iter().filter(|(name, _)| name == "set_lyrics_directive").map(|(_, body)| body["lyrics"].clone()).collect::<Vec<_>>();
            assert_eq!(words()[0], json!({ "id": name(0), "writers": [], "source": "MusicHub",
                "song_lines": [{ "offset_milliseconds": 1_000, "text": "Раз" }, { "offset_milliseconds": 2_500, "text": "Два" }] }));

            talk.order(Order::Words(true));
            station.until("the words on the screen", last("enable_lyrics_directive")).await;
            talk.order(Order::Pause(1));
            let place = hears(&mut news, Phase::Paused).await;
            play(&talk, 2, &song, place).await.unwrap();
            station.until("the words again", last("enable_lyrics_directive")).await;
            assert_eq!((station.names().as_str(), &words()[1]["id"]), ("audio_play set_lyrics_directive enable_lyrics_directive stop audio_play set_lyrics_directive enable_lyrics_directive", &name(1)));
            assert_eq!(reads.load(Ordering::Relaxed), 1, "one track is read once");
            talk.order(Order::Words(false));
            station.until("the cover", last("disable_lyrics_directive")).await;
            talk.order(Order::Words(true));
            station.until("the words", last("enable_lyrics_directive")).await;

            // The next one has words without times.
            play(&talk, 3, &poem, 0).await.unwrap();
            station.until("no old words", last("disable_lyrics_directive")).await;
            assert_eq!(words().len(), 2, "which stay in the app");
            talk.order(Order::Words(false));
            talk.order(Order::Words(true));
            sleep(Duration::from_millis(300)).await;
            assert!(station.names().ends_with("audio_play disable_lyrics_directive"), "nothing to show and nothing to take off: {}", station.names());
        });
    }

    #[test]
    fn a_speaker_the_music_does_not_need_is_left_alone() {
        block_on(async {
            let station = Station::new().await;
            let song = tone(60);
            let timed = song.id.to_string();
            let read: Read = Box::new(move |track| {
                let words = if track.key == timed { lyrics::parse("[00:01.00]Раз").unwrap() } else { Vec::new() };
                Box::pin(async move { words })
            });
            let (talk, _news) = call_with(&station, read).await;
            // The app has not put anything on the screen, so it takes nothing off.
            talk.order(Order::Words(true));
            play(&talk, 1, &tone(60), 0).await.unwrap();
            talk.order(Order::Words(false));
            sleep(Duration::from_millis(400)).await;
            assert_eq!(station.names(), "audio_play");

            play(&talk, 2, &song, 0).await.unwrap();
            station.until("the words", |speaker| speaker.got.len() == 3).await;
            talk.order(Order::Pause(2));
            station.until("silence", |speaker| speaker.since.is_none()).await;
            station.own("film");
            for open in [true, false, true] {
                talk.order(Order::Words(open));
            }
            sleep(Duration::from_millis(1_800)).await;
            assert_eq!(station.names(), "audio_play audio_play set_lyrics_directive stop", "in a pause it hears nothing");
            play(&talk, 3, &song, 5_000).await.unwrap();
            station.until("the words", |speaker| speaker.got.len() == 7).await;
            assert!(station.names().ends_with("stop audio_play set_lyrics_directive enable_lyrics_directive"), "{}", station.names());
            talk.order(Order::Pause(3));
            talk.order(Order::Words(false));
            play(&talk, 4, &song, 5_000).await.unwrap();
            station.until("the cover", |speaker| speaker.got.len() == 11).await;
            assert!(station.names().ends_with("stop audio_play set_lyrics_directive disable_lyrics_directive"), "{}", station.names());

            // The queue is over, and later the app goes away.
            talk.order(Order::Leave(4));
            station.until("silence", |speaker| speaker.since.is_none()).await;
            station.own("film");
            sleep(Duration::from_millis(GAP + 300)).await;
            talk.close().await;
            assert!(station.names().ends_with("disable_lyrics_directive stop closed"), "one stop is enough: {}", station.names());
            assert!(station.inside().since.is_some(), "the film goes on");
        });
    }

    #[test]
    fn what_waited_for_the_connection_does_not_reach_a_film() {
        block_on(async {
            let station = Station::new().await;
            let (talk, _news) = call(&station).await;
            play(&talk, 1, &tone(60), 0).await.unwrap();
            station.cut.notify_one();
            sleep(Duration::from_millis(100)).await;
            talk.order(Order::Pause(1));
            station.own("film");
            station.until("found again", |speaker| speaker.talks == 2).await;
            sleep(Duration::from_millis(500)).await;
            assert_eq!(station.names(), "audio_play");
        });
    }

    #[test]
    fn own_music_right_after_a_start_is_pushed_aside() {
        block_on(async {
            let station = Station::new().await;
            let (talk, mut news) = call(&station).await;
            station.inside().stubborn = true;
            play(&talk, 1, &tone(60), 5_000).await.unwrap();
            hears(&mut news, Phase::Playing).await;
            hears(&mut news, Phase::Loading).await;
            let place = hears(&mut news, Phase::Playing).await;
            assert!((5_300..6_500).contains(&place), "told again from {place}");
            assert_eq!(station.plays().len(), 2);
        });
    }

    #[test]
    fn a_broken_connection_is_taken_up_again() {
        block_on(async {
            let station = Station::new().await;
            let (talk, mut news) = call(&station).await;
            play(&talk, 1, &tone(60), 0).await.unwrap();
            station.cut.notify_one();
            station.until("found again", |speaker| speaker.talks == 2).await;
            assert_eq!(station.plays().len(), 1, "the music plays on meanwhile");

            // The track ends while nobody can hear of it.
            talk.order(Order::Seek(58_500));
            station.until("moved", |speaker| speaker.at() > 58.0).await;
            station.inside().away = true;
            station.cut.notify_one();
            sleep(Duration::from_millis(1_900)).await;
            station.inside().away = false;
            hears(&mut news, Phase::Ended).await;

            // A pause nobody has heard of is told after the return.
            play(&talk, 2, &tone(60), 0).await.unwrap();
            station.cut.notify_one();
            sleep(Duration::from_millis(100)).await;
            talk.order(Order::Pause(2));
            station.until("silence", |speaker| speaker.since.is_none() && speaker.talks == 4).await;
            assert!(station.names().ends_with("audio_play stop"));
            while let Ok(heard) = news.try_recv() {
                assert!(!matches!(heard, News::Track { turn: 2, phase: Phase::Ended | Phase::Lost, .. }));
            }

            // In a pause it is looked for when it is needed.
            station.cut.notify_one();
            sleep(Duration::from_millis(900)).await;
            assert_eq!(station.inside().talks, 4);
            play(&talk, 3, &tone(60), 0).await.unwrap();
            assert_eq!(station.inside().talks, 5);
            while news.try_recv().is_ok() {}

            station.inside().away = true;
            station.cut.notify_one();
            let gone = async { while news.recv().await.expect("the last word") != News::Gone {} };
            timeout(Duration::from_secs(12), gone).await.expect("given up");
        });
    }

    #[test]
    fn a_silent_speaker_is_asked_and_a_dead_connection_noticed() {
        block_on(async {
            let station = Station::new().await;
            let (talk, _news) = call(&station).await;
            play(&talk, 1, &tone(60), 0).await.unwrap();
            station.inside().quiet = true;
            let asked = station.inside().asked;
            station.until("asked", |speaker| speaker.asked > asked).await;
            assert_eq!(station.inside().talks, 1);
            station.inside().mute = true;
            station.until("called anew", |speaker| speaker.talks == 2).await;
        });
    }

    #[test]
    fn a_long_pause_is_no_dead_connection() {
        block_on(async {
            let station = Station::new().await;
            let (talk, _news) = call(&station).await;
            let sound = tone(60);
            play(&talk, 1, &sound, 0).await.unwrap();
            talk.order(Order::Pause(1));
            sleep(Duration::from_millis(10_500)).await;
            station.inside().mute = true;
            let begun = play(&talk, 2, &sound, 0);
            // An answer that takes its time.
            let answer = async {
                sleep(Duration::from_millis(600)).await;
                station.inside().mute = false;
                station.speak.notify_one();
            };
            tokio::join!(begun, answer).0.unwrap();
            assert_eq!(station.inside().talks, 1);
        });
    }

    #[test]
    fn a_track_that_does_not_begin_says_why() {
        block_on(async {
            let station = Station::new().await;
            let (talk, mut news) = call(&station).await;
            station.inside().deaf = true;
            let error = play(&talk, 1, &tone(5), 0).await.unwrap_err();
            assert_eq!(error.kind, Kind::Refusal, "every next track would meet the same");
            assert!(error.message.contains("брандмауэре Windows"), "{}", error.message);
            station.inside().deaf = false;
            play(&talk, 2, &tone(5), 0).await.unwrap();
            station.inside().deaf = true;
            assert_eq!(play(&talk, 3, &tone(5), 0).await.unwrap_err().kind, Kind::Fault, "the queue may pass over it");
            station.until("told to stop", |speaker| speaker.got.last().is_some_and(|(name, _)| name == "stop")).await;
            while news.try_recv().is_ok() {}

            // Its file is gone.
            station.inside().deaf = false;
            play(&talk, 4, &Arc::new(Sound::file("C:/no/such/file.mp3".into(), false)), 7_000).await.unwrap();
            assert_eq!(hears(&mut news, Phase::Lost).await, 7_000, "the page opens it anew from its place");
        });
    }

    #[test]
    fn a_speaker_that_wakes_up_is_found_at_the_first_asking() {
        block_on(async {
            let station = Station::new().await;
            station.inside().away = true;
            let wakes = async {
                sleep(Duration::from_secs(4)).await;
                station.inside().away = false;
            };
            let ((talk, _news), ()) = tokio::join!(call(&station), wakes);
            play(&talk, 1, &tone(5), 0).await.unwrap();
        });
    }

    #[test]
    fn another_device_gets_nothing() {
        block_on(async {
            let station = Station::new().await;
            let mut other = PAIR.0.clone();
            *other.last_mut().unwrap() ^= 1;
            let speaker = Speaker { certificate: pem("CERTIFICATE", &other), ..station.speaker.clone() };
            let from = Instant::now();
            let refused = Talk::open(speaker, ask(), wordless(), |_| {}).await.err().expect("a stranger");
            assert!(from.elapsed() < Duration::from_secs(2), "it does not turn into the speaker, so there is nothing to wait for");
            assert!(refused.message.starts_with("Колонка «Лайт» не отвечает"), "{}", refused.message);
            let ask = ask();
            let _ = ask().await;
            let refused = Talk::open(station.speaker.clone(), ask, wordless(), |_| {}).await.err().expect("no pass");
            assert!(refused.message.starts_with("Яндекс не ответил, без него к колонке «Лайт» не подключиться"), "{}", refused.message);
            let speaker = station.inside();
            assert_eq!((speaker.talks, speaker.asked), (0, 0), "it has never seen the pass");
        });
    }

    #[test]
    fn the_page_and_the_talk_speak_one_language() {
        let order = |order: Value| serde_json::from_value::<Order>(order);
        assert!(matches!(order(json!({ "pause": 3 })), Ok(Order::Pause(3))) && matches!(order(json!({ "leave": 3 })), Ok(Order::Leave(3))));
        assert!(matches!(order(json!({ "seek": 1_500 })), Ok(Order::Seek(1_500))) && matches!(order(json!({ "turn": 0.5 })), Ok(Order::Turn(level)) if level == 0.5));
        assert!(matches!(order(json!({ "words": true })), Ok(Order::Words(true))));
        assert!(order(json!({ "play": {} })).is_err(), "a sound comes from the core");
        let news = News::Track { turn: 3, phase: Phase::Playing, position: 1_000, duration: 2_000 };
        assert_eq!(serde_json::to_value(news).unwrap(), json!({ "track": { "turn": 3, "phase": "playing", "position": 1_000, "duration": 2_000 } }));
        assert_eq!(serde_json::to_value([News::Volume(0.2), News::Gone]).unwrap(), json!([{ "volume": 0.2 }, "gone"]));
    }
}
