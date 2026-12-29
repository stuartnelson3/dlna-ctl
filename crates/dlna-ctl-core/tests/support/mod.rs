//! A fake media server and a fake renderer, on this computer.
//!
//! The renderer gets the audio like a real one, and plays it without sound, at
//! the normal speed. It notes each frame that it gets.

pub mod flac;

use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::flac::FrameReader;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

/// How much audio the renderer wants before it plays.
const BUFFER: Duration = Duration::from_millis(500);
/// How long the renderer needs before it asks for the audio.
const START: Duration = Duration::from_millis(300);
/// How long each file plays that is not FLAC.
pub const OTHER_LENGTH: Duration = Duration::from_secs(2);

/// How the renderer behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// It asks for each URL twice, and drops the first connection. At the end
    /// of a joined stream, it does not say `STOPPED`. The SA2 does both.
    LikeSa2,
    NeverOpens,
    NoPosition,
    /// It does not answer `Stop`.
    IgnoresStop,
}

/// Whether the media server sends its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Files {
    Ready,
    /// It sends each file only up to [`File::breaks_at`], and closes.
    Gone,
    /// The same, but then it answers that it is not ready, like `dlna-rs`
    /// before the end of its first scan.
    NotReady,
}

/// Both devices. They end when this is dropped.
pub struct Fakes {
    pub server: HttpUrl,
    files: Arc<Mutex<Files>>,
    pub renderer: HttpUrl,
    pub amp: Amp,
    _runtime: Runtime,
}

/// A track of the media server.
#[derive(Clone)]
pub struct File {
    pub name: &'static str,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub duration: Duration,
    /// How much of it the server sends when it is not [`Files::Ready`].
    pub breaks_at: usize,
}

/// A container of the media server.
pub struct Album {
    pub id: &'static str,
    pub title: &'static str,
    pub artist: &'static str,
    /// More attributes for each file, such as `bitsPerSample="16"`.
    pub format: &'static str,
    pub files: Vec<File>,
}

impl Fakes {
    /// The container `album` has these files.
    pub fn start(files: Vec<File>, mode: Mode) -> Self {
        let album = Album {
            id: "album",
            title: "Album",
            artist: "Artist",
            format: "",
            files,
        };
        Self::start_at(Ipv4Addr::LOCALHOST, vec![album], mode)
    }

    pub fn start_at(address: Ipv4Addr, albums: Vec<Album>, mode: Mode) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let amp = Amp(Arc::new(Mutex::new(AmpState::new(mode))));
        let files = Arc::new(Mutex::new(Files::Ready));
        let (server, renderer) = runtime.block_on(async {
            let library = Arc::new(albums);
            let state = Arc::clone(&files);
            let server = serve(address, move |request| {
                let files = *state.lock().unwrap();
                let reply = library_reply(&library, files, &request);
                async move { Some(reply) }
            })
            .await;
            let device = amp.clone();
            let renderer = serve(address, move |request| {
                let device = device.clone();
                async move { device.reply(&request) }
            })
            .await;
            (server, renderer)
        });
        Self {
            server,
            files,
            renderer,
            amp,
            _runtime: runtime,
        }
    }

    /// This is for the connections from now on.
    pub fn set_files(&self, files: Files) {
        *self.files.lock().unwrap() = files;
    }
}

struct Request {
    target: String,
    host: String,
    range: Option<usize>,
    body: String,
}

struct Reply {
    head: String,
    body: Vec<u8>,
    /// Sends only this much of the body, and then closes.
    breaks_at: Option<usize>,
}

fn ok(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        head: "HTTP/1.1 200 OK".to_string(),
        body: body.into(),
        breaks_at: None,
    }
}

/// Opens a port, and answers each connection once. `None` is no answer.
async fn serve<F, R>(address: Ipv4Addr, answer: F) -> HttpUrl
where
    F: Fn(Request) -> R + Clone + Send + Sync + 'static,
    R: Future<Output = Option<Reply>> + Send,
{
    let listener = TcpListener::bind((address, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                let Ok(request) = read_request(&mut stream).await else {
                    return;
                };
                let Some(reply) = answer(request).await else {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return;
                };
                let head = format!(
                    "{}\r\nContent-Length: {}\r\n\r\n",
                    reply.head,
                    reply.body.len()
                );
                let end = reply.breaks_at.unwrap_or(reply.body.len());
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&reply.body[..end]).await;
            });
        }
    });
    let url = format!("http://{address}:{port}/description.xml");
    HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap()
}

async fn read_request(stream: &mut TcpStream) -> io::Result<Request> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await?);
    }
    let head = String::from_utf8(head).unwrap();
    let header = |name: &str| {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim().to_string())
    };
    let length = header("content-length").map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    let range = header("range").map(|range| {
        let range = range.strip_prefix("bytes=").unwrap();
        range.split('-').next().unwrap().parse().unwrap()
    });
    Ok(Request {
        target: head.split(' ').nth(1).unwrap().to_string(),
        host: header("host").unwrap(),
        range,
        body: String::from_utf8(body).unwrap(),
    })
}

fn description(name: &str, services: &[&str]) -> Reply {
    let services: String = services
        .iter()
        .map(|service| {
            format!(
                "<service><serviceType>urn:schemas-upnp-org:service:{service}:1</serviceType>\
                 <controlURL>/{service}</controlURL><SCPDURL>/{service}.xml</SCPDURL></service>"
            )
        })
        .collect();
    ok(format!(
        "<root><device><friendlyName>{name}</friendlyName><modelName>Fake</modelName>\
         <UDN>uuid:{name}</UDN><serviceList>{services}</serviceList></device></root>"
    ))
}

fn soap(action: &str, arguments: &str) -> Reply {
    ok(format!(
        "<Envelope><Body><{action}Response>{arguments}</{action}Response></Body></Envelope>"
    ))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The text between the tags `name` in a request.
fn argument(request: &Request, name: &str) -> String {
    let (_, rest) = request.body.split_once(&format!("<{name}>")).unwrap();
    let value = rest.split_once('<').unwrap().0;
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn library_reply(albums: &[Album], state: Files, request: &Request) -> Reply {
    match request.target.as_str() {
        "/description.xml" => description("Library", &["ContentDirectory"]),
        "/ContentDirectory" if request.body.contains("<SearchCriteria>") => {
            let criteria = argument(request, "SearchCriteria");
            search(albums, &criteria, &request.host)
        }
        "/ContentDirectory" => {
            let start: usize = argument(request, "StartingIndex").parse().unwrap();
            let id = argument(request, "ObjectID");
            if argument(request, "BrowseFlag") == "BrowseMetadata" {
                return one_object(albums, &id, &request.host);
            }
            let all: Vec<String> = match albums.iter().find(|album| album.id == id) {
                Some(album) => {
                    let files = album.files.iter();
                    files.map(|file| item(album, file, &request.host)).collect()
                }
                None if id == "0" => albums.iter().map(container).collect(),
                None => vec![],
            };
            let list = all[start.min(all.len())..].concat();
            let list = escape(&format!("<DIDL-Lite>{list}</DIDL-Lite>"));
            let total = all.len();
            let arguments = format!("<Result>{list}</Result><TotalMatches>{total}</TotalMatches>");
            soap("Browse", &arguments)
        }
        path if path.starts_with("/cover/") => {
            let id = &path["/cover/".len()..];
            let index = albums.iter().position(|album| album.id == id);
            index.map_or_else(not_found, cover)
        }
        path => {
            let mut files = albums.iter().flat_map(|album| &album.files);
            let file = files.find(|file| path == file.path());
            let Some(file) = file else {
                return not_found();
            };
            let start = request.range.unwrap_or(0);
            if state == Files::NotReady && start >= file.breaks_at {
                return Reply {
                    head: "HTTP/1.1 503 Service Unavailable".to_string(),
                    ..ok("")
                };
            }
            let total = file.bytes.len();
            let head = match request.range {
                Some(_) => format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}",
                    total - 1
                ),
                None => "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes".to_string(),
            };
            Reply {
                head,
                body: file.bytes[start..].to_vec(),
                breaks_at: (state != Files::Ready).then(|| file.breaks_at.saturating_sub(start)),
            }
        }
    }
}

fn not_found() -> Reply {
    Reply {
        head: "HTTP/1.1 404 Not Found".to_string(),
        ..ok("")
    }
}

/// A picture with another colour for each album.
fn cover(index: usize) -> Reply {
    let hue = index * 67 % 360;
    Reply {
        head: "HTTP/1.1 200 OK\r\nContent-Type: image/svg+xml".to_string(),
        ..ok(format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 60 60\">\
             <rect width=\"60\" height=\"60\" fill=\"hsl({hue} 45% 35%)\"/>\
             <circle cx=\"38\" cy=\"24\" r=\"13\" fill=\"hsl({hue} 60% 70%)\"/></svg>"
        ))
    }
}

/// Knows only the criteria that `dlna-ctl` sends: every word must be in the
/// title, the artist or the album.
fn search(albums: &[Album], criteria: &str, host: &str) -> Reply {
    let words = criteria.split("dc:title contains \"").skip(1);
    let words: Vec<String> = words
        .map(|rest| rest.split('"').next().unwrap().to_lowercase())
        .collect();
    let has_all = |text: String| {
        let text = text.to_lowercase();
        words.iter().all(|word| text.contains(word))
    };
    let mut found = Vec::new();
    for album in albums {
        if has_all(format!("{}\n{}", album.title, album.artist)) {
            found.push(container(album));
        }
    }
    for album in albums {
        for file in &album.files {
            let text = format!("{}\n{}\n{}", file.name, album.artist, album.title);
            if has_all(text) {
                found.push(item(album, file, host));
            }
        }
    }
    let list = escape(&format!("<DIDL-Lite>{}</DIDL-Lite>", found.concat()));
    let total = found.len();
    let arguments = format!("<Result>{list}</Result><TotalMatches>{total}</TotalMatches>");
    soap("Search", &arguments)
}

/// The album or the track with this ID.
fn one_object(albums: &[Album], id: &str, host: &str) -> Reply {
    let album = albums.iter().find(|album| album.id == id).map(container);
    let mut files = albums
        .iter()
        .flat_map(|album| album.files.iter().map(move |file| (album, file)));
    let file = files.find(|(_, file)| file.name == id);
    let Some(object) = album.or(file.map(|(album, file)| item(album, file, host))) else {
        return Reply {
            head: "HTTP/1.1 500 X".to_string(),
            ..ok("<Envelope><Body><Fault><detail><errorCode>701</errorCode>\
                  <errorDescription>No such object</errorDescription></detail></Fault>\
                  </Body></Envelope>")
        };
    };
    let list = escape(&format!("<DIDL-Lite>{object}</DIDL-Lite>"));
    let arguments = format!("<Result>{list}</Result><TotalMatches>1</TotalMatches>");
    soap("Browse", &arguments)
}

impl File {
    fn path(&self) -> String {
        format!("/{}", self.name.replace([' ', '<', '>', '='], "_"))
    }
}

fn container(album: &Album) -> String {
    let Album {
        id, title, artist, ..
    } = album;
    let count = album.files.len();
    format!(
        "<container id=\"{id}\" childCount=\"{count}\"><title>{title}</title>\
         <artist>{artist}</artist></container>"
    )
}

fn item(album: &Album, file: &File, host: &str) -> String {
    let Album {
        id,
        title,
        artist,
        format,
        ..
    } = album;
    let (name, mime) = (escape(file.name), file.mime);
    let (path, time) = (file.path(), clock(file.duration));
    let millis = file.duration.subsec_millis();
    format!(
        "<item id=\"{name}\"><title>{name}</title><artist>{artist}</artist>\
         <album>{title}</album><albumArtURI>http://{host}/cover/{id}</albumArtURI><res protocolInfo=\"http-get:*:{mime}:*\" \
         duration=\"{time}.{millis:03}\" {format}>http://{host}{path}</res></item>"
    )
}

/// For example `0:03:20`.
fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// The renderer. A clone is the same device.
#[derive(Clone)]
pub struct Amp(Arc<Mutex<AmpState>>);

pub struct AmpState {
    mode: Mode,
    uri: String,
    state: &'static str,
    /// When the sound began.
    playing_since: Option<Instant>,
    /// How much audio arrived.
    received: Duration,
    is_complete: bool,
    paused_at: Option<Duration>,
    /// When the last `Play` came.
    play_at: Option<Instant>,
    pub volume: u16,
    /// How many times the document with the range of the volume breaks off.
    pub broken_ranges: usize,
    /// Each command, without the requests that only read.
    pub commands: Vec<String>,
    /// The number in each frame that arrived, for the last stream.
    pub frames: Vec<u16>,
    /// The sound had to wait for audio.
    pub has_waited: bool,
    /// The most audio that the renderer had and did not play yet.
    pub most_ahead: Duration,
    /// How many times a stream or a file was asked for.
    pub requests: HashMap<String, usize>,
    player: Option<JoinHandle<()>>,
}

impl AmpState {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            uri: String::new(),
            state: "STOPPED",
            playing_since: None,
            received: Duration::ZERO,
            is_complete: false,
            paused_at: None,
            play_at: None,
            volume: 20,
            broken_ranges: 0,
            commands: Vec::new(),
            frames: Vec::new(),
            has_waited: false,
            most_ahead: Duration::ZERO,
            requests: HashMap::new(),
            player: None,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.state == "PLAYING"
    }

    fn has_just_started(&self) -> bool {
        self.play_at
            .is_some_and(|at| at.elapsed() < Duration::from_millis(100))
    }

    /// Whether the stream ended.
    pub fn is_complete(&self) -> bool {
        self.is_complete
    }

    fn position(&self) -> Duration {
        if let Some(position) = self.paused_at {
            return position;
        }
        self.playing_since
            .map_or(Duration::ZERO, |since| since.elapsed().min(self.received))
    }

    /// Looks whether the sound ended.
    fn update(&mut self) {
        let is_at_end = self.state == "PLAYING"
            && self.is_complete
            && self
                .playing_since
                .is_some_and(|since| since.elapsed() >= self.received);
        if is_at_end {
            self.state = match self.mode {
                Mode::LikeSa2 if !self.frames.is_empty() => "TRANSITIONING",
                _ => "STOPPED",
            };
        }
    }

    fn halt(&mut self) {
        if let Some(player) = self.player.take() {
            player.abort();
        }
        self.state = "STOPPED";
        self.playing_since = None;
        self.paused_at = None;
    }

    fn receive(&mut self, audio: Duration) {
        if self
            .playing_since
            .is_some_and(|since| since.elapsed() > self.received)
        {
            self.has_waited = true;
        }
        self.received += audio;
        let ahead = self.received.saturating_sub(self.position());
        self.most_ahead = self.most_ahead.max(ahead);
        if self.playing_since.is_none() && self.received >= BUFFER {
            self.start();
        }
    }

    fn start(&mut self) {
        self.playing_since = Some(Instant::now());
        self.state = "PLAYING";
    }
}

impl Amp {
    pub fn lock(&self) -> MutexGuard<'_, AmpState> {
        self.0.lock().unwrap()
    }

    /// Another app starts its music.
    pub fn take_over(&self) {
        let mut state = self.lock();
        state.halt();
        state.uri = "http://127.0.0.1/other".to_string();
        state.state = "PLAYING";
    }

    fn reply(&self, request: &Request) -> Option<Reply> {
        let (_, rest) = request.body.split_once("<u:").unwrap_or_default();
        let action = rest.split([' ', '>']).next().unwrap_or_default();
        let mut state = self.lock();
        state.update();
        let is_read = action.is_empty() || action.starts_with("Get");
        if !is_read {
            let value = match action {
                "SetVolume" => format!(" {}", argument(request, "DesiredVolume")),
                "Seek" => format!(" {}", argument(request, "Target")),
                _ => String::new(),
            };
            state.commands.push(format!("{action}{value}"));
        }
        match action {
            "" if request.target == "/description.xml" => {
                let services = ["AVTransport", "RenderingControl"];
                return Some(description("Amp", &services));
            }
            "" if state.broken_ranges > 0 => {
                state.broken_ranges -= 1;
                return Some(Reply {
                    breaks_at: Some(0),
                    ..ok("<scpd>")
                });
            }
            "" => {
                return Some(ok(
                    "<scpd><stateVariable><name>Volume</name><allowedValueRange>\
                     <minimum>0</minimum><maximum>100</maximum></allowedValueRange>\
                     </stateVariable></scpd>",
                ));
            }
            "SetAVTransportURI" => {
                state.halt();
                state.uri = argument(request, "CurrentURI");
                state.frames.clear();
            }
            "Play" if state.paused_at.is_some() => {
                let position = state.paused_at.take().unwrap();
                state.playing_since = Some(Instant::now() - position);
                state.state = "PLAYING";
            }
            "Play" => {
                state.halt();
                state.play_at = Some(Instant::now());
                state.state = "TRANSITIONING";
                state.received = Duration::ZERO;
                state.is_complete = false;
                let amp = self.clone();
                state.player = Some(tokio::spawn(async move { amp.play().await }));
            }
            "Pause" => {
                state.paused_at = Some(state.position());
                state.state = "PAUSED_PLAYBACK";
            }
            "Seek" => {
                let target = argument(request, "Target");
                let parts = target.split(':').map(|part| part.parse::<u64>().unwrap());
                let position = Duration::from_secs(parts.fold(0, |sum, part| sum * 60 + part));
                match &mut state.paused_at {
                    Some(paused_at) => *paused_at = position,
                    None => state.playing_since = Some(Instant::now() - position),
                }
            }
            "Stop" if state.mode == Mode::IgnoresStop => return None,
            // The SA2 accepts this one, and plays anyway.
            "Stop" if state.mode == Mode::LikeSa2 && state.has_just_started() => {}
            "Stop" => state.halt(),
            "SetVolume" => state.volume = argument(request, "DesiredVolume").parse().unwrap(),
            "GetVolume" => {
                let volume = state.volume;
                let volume = format!("<CurrentVolume>{volume}</CurrentVolume>");
                return Some(soap(action, &volume));
            }
            "GetTransportInfo" => {
                let state = state.state;
                let state = format!("<CurrentTransportState>{state}</CurrentTransportState>");
                return Some(soap(action, &state));
            }
            "GetPositionInfo" => {
                let position = match state.mode {
                    Mode::NoPosition => "NOT_IMPLEMENTED".to_string(),
                    _ => clock(state.position()),
                };
                let uri = escape(&state.uri);
                return Some(soap(
                    action,
                    &format!("<TrackURI>{uri}</TrackURI><RelTime>{position}</RelTime>"),
                ));
            }
            other => panic!("{other} is not known"),
        }
        Some(soap(action, ""))
    }

    async fn play(self) {
        let (mode, uri) = {
            let state = self.lock();
            (state.mode, state.uri.clone())
        };
        tokio::time::sleep(START).await;
        let first = match mode {
            Mode::NeverOpens => return,
            Mode::LikeSa2 => Some(self.get(&uri).await.unwrap()),
            _ => None,
        };
        let mut stream = self.get(&uri).await.unwrap();
        drop(first);

        let mut frames = FrameReader::new();
        let mut buffer = vec![0; 16 * 1024];
        let mut is_flac = true;
        while let Ok(count) = stream.read(&mut buffer).await
            && count > 0
        {
            frames.push(&buffer[..count]);
            is_flac = is_flac && self.receive(&mut frames);
        }
        frames.end();
        let is_flac = is_flac && self.receive(&mut frames);
        let mut state = self.lock();
        if !is_flac {
            state.receive(OTHER_LENGTH);
        }
        state.is_complete = true;
        if state.playing_since.is_none() {
            state.start();
        }
    }

    /// False if the audio is not FLAC.
    fn receive(&self, frames: &mut FrameReader) -> bool {
        loop {
            match frames.next_frame() {
                Ok(Some(frame)) => {
                    let mut state = self.lock();
                    state.frames.push(flac::number_in(frame.bytes()));
                    state.receive(frame.format().duration(frame.samples().into()));
                }
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }

    /// Asks for a URL, and reads the head of the reply.
    async fn get(&self, uri: &str) -> io::Result<TcpStream> {
        *self.lock().requests.entry(uri.to_string()).or_default() += 1;
        let (host, path) = uri
            .strip_prefix("http://")
            .unwrap()
            .split_once('/')
            .unwrap();
        let mut stream = TcpStream::connect(host).await?;
        let request = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        stream.write_all(request.as_bytes()).await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await?);
        }
        assert!(head.starts_with(b"HTTP/1.0 200") || head.starts_with(b"HTTP/1.1 200"));
        Ok(stream)
    }
}
