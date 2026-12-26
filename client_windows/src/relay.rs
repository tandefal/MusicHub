//! Hands the playing sound over to a speaker in the home network. The links of the services would not all open there: some are signed
//! for the address of this computer or need its way around the blocking, and a download is a file on its disk. It also starts a track
//! faster than a link to the internet. The sound has an address nobody can guess, and there is nothing else here.

use crate::audio::{PART, Sound, asked_range};
use crate::model::Result;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::async_runtime::{JoinHandle, spawn};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

/// No request of a speaker is longer.
const HEAD: u64 = 8_192;
const LIST: &str = "list.m3u8";
/// The name the playlist calls the sound by.
const SOUND: &str = "sound.m4a";

pub struct Relay {
    address: SocketAddr,
    shared: Arc<Shared>,
    /// The ids of the sounds whose source has failed.
    pub failed: UnboundedReceiver<u64>,
    server: JoinHandle<()>,
}

struct Shared {
    /// The current sound with its playlist, if it needs one, and the name both have in the link.
    offer: Mutex<Option<(String, Arc<Sound>, Option<String>)>>,
    fetched: AtomicBool,
    failed: UnboundedSender<u64>,
}

impl Relay {
    /// Listens at `own`, the address of this computer in the network of the speaker.
    pub async fn open(own: IpAddr) -> io::Result<Self> {
        let listener = TcpListener::bind((own, 0)).await?;
        let (tell, failed) = unbounded_channel();
        let shared = Arc::new(Shared { offer: Mutex::default(), fetched: AtomicBool::new(false), failed: tell });
        let address = listener.local_addr()?;
        let server = spawn(serve(listener, shared.clone()));
        Ok(Self { address, shared, failed, server })
    }

    pub fn own(&self) -> IpAddr {
        self.address.ip()
    }

    /// A network that has changed can leave behind a port that takes no connections any more, and then a new one opens. False when the
    /// address itself is gone.
    pub async fn renew(&mut self) -> bool {
        let answer = timeout(Duration::from_millis(300), TcpStream::connect(self.address)).await;
        // The tunnel of a VPN answers for any address, but only this computer calls itself from the same one.
        if matches!(&answer, Ok(Ok(socket)) if socket.local_addr().is_ok_and(|from| from.ip() == self.own())) {
            return true;
        }
        let fresh = Self::open(self.own()).await;
        fresh.map(|relay| *self = relay).is_ok()
    }

    /// A new link to the sound and the format to name with it; the link given before stops working.
    pub async fn offer(&self, sound: Arc<Sound>) -> Result<(&'static str, String)> {
        let list = playlist(&*sound.part(0).await?);
        // The speaker finds the codec of a plain file out by itself, but without a format it knows it drops the command.
        let (format, file) = if list.is_some() { ("HLS", LIST) } else { ("MP3", SOUND) };
        let name = Uuid::new_v4().to_string();
        let link = format!("http://{}/{name}/{file}", self.address);
        *self.shared.offer.lock().unwrap() = Some((name, sound, list));
        Ok((format, link))
    }

    /// Whether anything has ever been asked for here. If not, the firewall of Windows may stand between.
    pub fn fetched(&self) -> bool {
        self.shared.fetched.load(Ordering::Relaxed)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>) {
    // They end with the relay: in a pause a speaker would hold its connection, and the sound with it, for hours.
    let mut answers = JoinSet::new();
    loop {
        tokio::select! {
            socket = listener.accept() => match socket {
                Ok((socket, _)) => drop(answers.spawn(answer(socket, shared.clone()))),
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
            // A speaker that has gone asks again when it wants more.
            Some(_) = answers.join_next() => {}
        }
    }
}

async fn answer(mut socket: TcpStream, shared: Arc<Shared>) -> io::Result<()> {
    let Some(head) = timeout(Duration::from_secs(10), head(&mut socket)).await?? else { return Ok(()) };
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (request.next().unwrap_or_default(), request.next().unwrap_or_default());
    // A speaker adds a mark of its own to the address.
    let (name, file) = path.split('?').next().unwrap_or_default().trim_start_matches('/').split_once('/').unwrap_or_default();
    let offer = shared.offer.lock().unwrap().clone().filter(|(known, ..)| known == name && matches!(method, "GET" | "HEAD"));
    shared.fetched.fetch_or(offer.is_some(), Ordering::Relaxed);
    let sound = match (offer, file) {
        (Some((_, sound, _)), SOUND) => sound,
        (Some((.., Some(list))), LIST) => {
            start(&mut socket, "200 OK", list.len() as u64, "Content-Type: application/vnd.apple.mpegurl\r\n").await?;
            return if method == "GET" { socket.write_all(list.as_bytes()).await } else { Ok(()) };
        }
        _ => return start(&mut socket, "404 Not Found", 0, "").await,
    };
    let failed = |_| {
        let _ = shared.failed.send(sound.id);
        io::Error::other("the source has failed")
    };
    // The size is known once a part has been read.
    part(&sound, 0).await.map_err(failed)?;
    let size = sound.size();
    let range = lines.filter_map(|line| line.split_once(':')).find(|(name, _)| name.eq_ignore_ascii_case("range"));
    let range = range.and_then(|(_, value)| asked_range(value.trim()));
    let (from, to) = range.unwrap_or((0, None));
    if from >= size {
        return start(&mut socket, "416 Range Not Satisfiable", 0, &format!("Content-Range: bytes */{size}\r\n")).await;
    }
    let to = to.unwrap_or(u64::MAX).min(size - 1);
    let (status, place) = match range {
        Some(_) => ("206 Partial Content", format!("Content-Range: bytes {from}-{to}/{size}\r\n")),
        None => ("200 OK", String::new()),
    };
    // The speaker looks at the audio itself and not at its type.
    start(&mut socket, status, to - from + 1, &format!("Content-Type: application/octet-stream\r\n{place}")).await?;
    let mut at = from;
    while method == "GET" && at <= to {
        let part = part(&sound, at / PART).await.map_err(failed)?;
        let rest = part.get((at % PART) as usize..).unwrap_or_default();
        let piece = &rest[..rest.len().min((to - at + 1) as usize)];
        if piece.is_empty() {
            return Err(failed(crate::model::Error::fault("the file has become shorter")));
        }
        socket.write_all(piece).await?;
        at += piece.len() as u64;
    }
    socket.shutdown().await
}

async fn start(socket: &mut TcpStream, status: &str, length: u64, more: &str) -> io::Result<()> {
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n{more}\r\n");
    socket.write_all(head.as_bytes()).await
}

/// A source that has failed is asked again soon: a speaker that hears nothing for four seconds takes it for a failure, too, and may go
/// back to its own music.
async fn part(sound: &Sound, index: u64) -> Result<Arc<Vec<u8>>> {
    for wait in [500, 1_000] {
        if let Ok(part) = sound.part(index).await {
            return Ok(part);
        }
        sleep(Duration::from_millis(wait)).await;
    }
    sound.part(index).await
}

/// The playlist of an MP4 in fragments, by the index in front of them. VK and YouTube give such files, and a speaker plays one as a file
/// only from its beginning: from any other place it never starts, and a seek ends it for good. By a playlist it plays from everywhere.
fn playlist(start: &[u8]) -> Option<String> {
    let word = |at: usize| Some(u32::from_be_bytes(start.get(at..at + 4)?.try_into().ok()?));
    if start.get(4..8)? != b"ftyp" {
        return None;
    }
    let mut index = 0;
    while start.get(index + 4..index + 8)? != b"sidx" {
        let length = word(index)? as usize;
        // shortcut: fragments without an index get no playlist and play only from the beginning; list the fragments themselves if VK or
        // YouTube ever leave the index out.
        if matches!(&start[index + 4..index + 8], b"moof" | b"mdat") || length < 8 {
            return None;
        }
        index += length;
    }
    let after = index + word(index)? as usize;
    let scale = word(index + 16).filter(|scale| *scale > 0)?;
    // The second version of the box has longer times.
    let (first, table) = match start.get(index + 8)? {
        0 => (u64::from(word(index + 24)?), index + 28),
        _ => (u64::from(word(index + 28)?) << 32 | u64::from(word(index + 32)?), index + 36),
    };
    let count = (word(table)? & 0xFFFF) as usize;
    let (mut place, mut longest, mut parts) = (first.checked_add(after as u64)?, 0.0_f64, String::new());
    for at in (0..count).map(|part| table + 4 + part * 12) {
        let (length, seconds) = (word(at)?, f64::from(word(at + 4)?) / f64::from(scale));
        // The top bit is that of an index of indexes.
        if length >> 31 != 0 || at + 12 > after {
            return None;
        }
        parts += &format!("#EXTINF:{seconds:.6},\n#EXT-X-BYTERANGE:{length}@{place}\n{SOUND}\n");
        longest = longest.max(seconds);
        place += u64::from(length);
    }
    (count > 0).then(|| {
        format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n\
             #EXT-X-MAP:URI=\"{SOUND}\",BYTERANGE=\"{index}@0\"\n{parts}#EXT-X-ENDLIST\n",
            longest.ceil()
        )
    })
}

/// The first lines of a request, or None when it is not one.
async fn head(socket: &mut TcpStream) -> io::Result<Option<String>> {
    let (mut socket, mut bytes) = (socket.take(HEAD), Vec::new());
    while socket.read_buf(&mut bytes).await? > 0 {
        if let Some(end) = bytes.windows(4).position(|end| end == b"\r\n\r\n") {
            return Ok(Some(String::from_utf8_lossy(&bytes[..end]).into_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::{Client, Response, StatusCode};
    use tauri::async_runtime::block_on;

    /// Straight to the relay, whatever proxy Windows is set to.
    fn http() -> Client {
        Client::builder().no_proxy().build().unwrap()
    }

    /// Longer than two parts, so an answer has to go over their borders.
    fn body() -> Vec<u8> {
        b"ID3".iter().copied().chain((0..PART as usize * 2 + 1_000).map(|at| (at * 31 % 251) as u8)).collect()
    }

    fn sound() -> Arc<Sound> {
        Arc::new(Sound::whole(body()))
    }

    async fn ask(link: &str, range: &str) -> Response {
        let request = http().get(link);
        let request = if range.is_empty() { request } else { request.header("Range", range) };
        request.send().await.unwrap()
    }

    /// What comes back for the bytes sent as they are.
    async fn raw(relay: &Relay, request: &str) -> String {
        let mut socket = TcpStream::connect(relay.address).await.unwrap();
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        // A request that is too long is hung up on in the middle.
        let _ = socket.read_to_end(&mut answer).await;
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[test]
    fn a_speaker_gets_the_sound_whole_and_in_parts() {
        let body = body();
        block_on(async {
            let relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
            let (format, link) = relay.offer(sound()).await.unwrap();
            assert!(!relay.fetched() && format == "MP3");
            // The first request of a real speaker names more than there is and adds a mark to the address.
            let first = ask(&format!("{link}?vsid=abc"), "bytes=0-10485759").await;
            assert_eq!(first.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(first.headers()["Content-Range"], format!("bytes 0-{}/{}", body.len() - 1, body.len()));
            assert_eq!(first.content_length(), Some(body.len() as u64));
            assert_eq!(first.bytes().await.unwrap(), body);
            assert!(relay.fetched());
            let (from, to) = (PART as usize - 5, PART as usize * 2 + 5);
            assert_eq!(ask(&link, &format!("bytes={from}-{to}")).await.bytes().await.unwrap(), body[from..=to], "over two borders");
            let whole = ask(&link, "").await;
            assert_eq!((whole.status(), whole.headers().contains_key("Content-Range")), (StatusCode::OK, false));
            assert_eq!(whole.bytes().await.unwrap(), body);
            assert_eq!(ask(&link, &format!("bytes={}-", body.len())).await.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            let head = http().head(&link).send().await.unwrap();
            assert_eq!((head.status(), head.headers()["Content-Length"].to_str().unwrap()), (StatusCode::OK, body.len().to_string().as_str()));
        });
    }

    fn boxed(kind: &str, content: &[u8]) -> Vec<u8> {
        [&(content.len() as u32 + 8).to_be_bytes(), kind.as_bytes(), content].concat()
    }

    /// An index of the parts, each with its length and its time in thousandths of a second. `skipped` bytes stand before the first one.
    fn index(version: u8, skipped: u32, parts: &[(u32, u32)]) -> Vec<u8> {
        let mut content = vec![version, 0, 0, 0, 0, 0, 0, 1];
        let long = |value: u32| if version == 0 { value.to_be_bytes().to_vec() } else { u64::from(value).to_be_bytes().to_vec() };
        content.extend([1_000_u32.to_be_bytes().to_vec(), long(0), long(skipped), vec![0, 0], (parts.len() as u16).to_be_bytes().to_vec()].concat());
        for (length, time) in parts {
            content.extend([length.to_be_bytes(), time.to_be_bytes(), [0x90, 0, 0, 0]].concat());
        }
        boxed("sidx", &content)
    }

    #[test]
    fn an_mp4_in_fragments_gets_a_playlist() {
        let part = |length: usize| [boxed("moof", &[1; 12]), boxed("mdat", &vec![2; length - 28])].concat();
        let start = [boxed("ftyp", b"iso5    "), boxed("moov", &[0; 100])].concat();
        let file = |version, skipped: usize| {
            [start.clone(), index(version, skipped as u32, &[(300, 9_985), (200, 10_008), (100, 4_500)]), vec![0; skipped], part(300), part(200), part(100)].concat()
        };
        for (version, skipped) in [(0, 0), (0, 8), (1, 0), (1, 16)] {
            let whole = file(version, skipped);
            let (init, first) = (start.len(), whole.len() - 600);
            block_on(async {
                let relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
                let (format, link) = relay.offer(Arc::new(Sound::whole(whole.clone()))).await.unwrap();
                assert_eq!((format, link.ends_with("/list.m3u8")), ("HLS", true));
                let list = ask(&format!("{link}?vsid=abc"), "").await.text().await.unwrap();
                assert_eq!(list, format!("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:11\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n\
                    #EXT-X-MAP:URI=\"sound.m4a\",BYTERANGE=\"{init}@0\"\n#EXTINF:9.985000,\n#EXT-X-BYTERANGE:300@{first}\nsound.m4a\n\
                    #EXTINF:10.008000,\n#EXT-X-BYTERANGE:200@{}\nsound.m4a\n#EXTINF:4.500000,\n#EXT-X-BYTERANGE:100@{}\nsound.m4a\n#EXT-X-ENDLIST\n", first + 300, first + 500));
                let sound = link.replace("list.m3u8", "sound.m4a");
                assert_eq!(ask(&sound, &format!("bytes=0-{}", init - 1)).await.bytes().await.unwrap(), start);
                assert_eq!(ask(&sound, &format!("bytes={}-{}", first + 300, first + 499)).await.bytes().await.unwrap(), part(200), "a part is one fragment");
            });
        }
        let whole = file(0, 0);
        let none = |file: &[u8]| assert_eq!(playlist(file), None);
        none(&whole[..start.len() + 60]);
        none(&[start.clone(), part(300), index(0, 0, &[(300, 9_985)])].concat());
        none(&[start.clone(), index(0, 0, &[(1 << 31 | 300, 9_985)]), part(300)].concat());
        none(&[start.clone(), index(0, 0, &[]), part(300)].concat());
        none(&start);
        none(&body());
        for end in 0..whole.len() {
            // Whatever is cut off, it is only no playlist.
            let _ = playlist(&whole[..end]);
        }
    }

    #[test]
    fn nothing_else_is_there() {
        block_on(async {
            let relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
            let (old, link) = (relay.offer(sound()).await.unwrap().1, relay.offer(sound()).await.unwrap().1);
            let (base, path) = link.split_at(link.find("/sound").unwrap() - 37);
            let name = &path[..37];
            for other in [&old, base, &format!("{base}/"), &format!("{base}{name}"), &format!("{base}{name}/"), &format!("{base}{name}/{LIST}"), &format!("{base}{name}/x"), &format!("{base}/sound.m4a")] {
                assert_eq!(ask(other, "").await.status(), StatusCode::NOT_FOUND, "{other}");
            }
            assert_eq!(http().post(&link).send().await.unwrap().status(), StatusCode::NOT_FOUND);
            // Junk in place of a request ends that talk and nothing more.
            assert!(raw(&relay, "\r\n\r\n").await.starts_with("HTTP/1.1 404"));
            assert!(raw(&relay, &format!("GET {path} HTTP/1.1\r\nRange: bytes=99999999999999999999999-\r\n\r\n")).await.starts_with("HTTP/1.1 200"));
            assert_eq!(raw(&relay, &format!("GET {path} HTTP/1.1\r\nX: {}\r\n\r\n", "x".repeat(HEAD as usize))).await, "", "a head without an end");
            assert_eq!(ask(&link, "bytes=0-9").await.bytes().await.unwrap().len(), 10);
            let mut held = TcpStream::connect(relay.address).await.unwrap();
            sleep(Duration::from_millis(100)).await;
            drop(relay);
            let end = timeout(Duration::from_secs(2), held.read(&mut [0])).await.expect("the relay hangs up when it goes");
            assert!(!end.is_ok_and(|read| read > 0));
            assert!(http().get(&link).send().await.is_err(), "and the address is gone with the relay");
        });
    }

    #[test]
    fn a_source_that_comes_back_is_read_on() {
        let file = std::env::temp_dir().join(format!("musichub-relay-back-{}.mp3", std::process::id()));
        std::fs::write(&file, body()).unwrap();
        block_on(async {
            let mut relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
            let link = relay.offer(Arc::new(Sound::file(file.clone(), false))).await.unwrap().1;
            std::fs::remove_file(&file).unwrap();
            let back = async {
                sleep(Duration::from_millis(700)).await;
                std::fs::write(&file, body()).unwrap();
            };
            let (answer, ()) = tokio::join!(ask(&link, "bytes=9-"), back);
            assert_eq!(answer.bytes().await.unwrap(), body()[9..]);
            assert!(relay.failed.try_recv().is_err());
        });
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_dead_port_gives_way_to_a_new_one() {
        block_on(async {
            let mut relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
            let port = relay.address.port();
            assert!(relay.renew().await && relay.address.port() == port, "a good one stays");
            relay.server.abort();
            sleep(Duration::from_millis(100)).await;
            assert!(relay.renew().await);
            let link = relay.offer(sound()).await.unwrap().1;
            assert_eq!(ask(&link, "bytes=0-9").await.bytes().await.unwrap().len(), 10);
            relay.server.abort();
            // An address of the documentation, which no computer has.
            relay.address = "203.0.113.7:9".parse().unwrap();
            assert!(!relay.renew().await);
        });
    }

    #[test]
    fn a_dead_source_is_told_of() {
        let file = std::env::temp_dir().join(format!("musichub-relay-{}.mp3", std::process::id()));
        std::fs::write(&file, body()).unwrap();
        let sound = Arc::new(Sound::file(file.clone(), false));
        block_on(async {
            let mut relay = Relay::open([127, 0, 0, 1].into()).await.unwrap();
            let (id, link) = (sound.id, relay.offer(sound).await.unwrap().1);
            assert_eq!(ask(&link, "bytes=0-9").await.status(), StatusCode::PARTIAL_CONTENT);
            std::fs::remove_file(&file).unwrap();
            assert!(http().get(&link).send().await.is_err());
            assert_eq!(relay.failed.recv().await, Some(id));
        });
    }
}
