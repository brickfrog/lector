//! A single book, on loopback only. Routes never turn a URL into a filesystem path.
use super::{Pages, Playlist};
use crate::SR;
use anyhow::{ensure, Context, Result};
use std::{
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener},
    path::Path,
    sync::{Arc, Mutex},
};
use tiny_http::{Header, Method, Request, Response, ResponseBox, Server, StatusCode};

pub(super) struct Audio {
    pub(super) file: Arc<Mutex<File>>,
    prefix: Vec<u8>,
    length: u64,
    mime: &'static str,
}

impl Audio {
    pub(super) fn open(path: &Path, mime: &'static str, raw_pcm: bool) -> Result<Self> {
        let file = File::open(path)?;
        let stat = file.metadata()?;
        ensure!(
            stat.is_file() && stat.len() > 0,
            "expected a nonempty audio file"
        );
        let prefix = if raw_pcm {
            wav_header(stat.len())?
        } else {
            vec![]
        };
        let length = stat.len() + prefix.len() as u64;
        ensure!(
            usize::try_from(length).is_ok(),
            "file too large for this platform"
        );
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
            prefix,
            length,
            mime,
        })
    }

    pub(super) fn growing(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        ensure!(file.metadata()?.is_file(), "expected a PCM file");
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
            prefix: vec![],
            length: 0,
            mime: "audio/wav",
        })
    }

    // Keep the header and every range request for this URL at the same length.
    fn snapshot(&self, bytes: u64) -> Result<Arc<Self>> {
        let prefix = wav_header(bytes)?;
        let length = bytes + prefix.len() as u64;
        ensure!(
            usize::try_from(length).is_ok(),
            "file too large for this platform"
        );
        Ok(Arc::new(Self {
            file: self.file.clone(),
            prefix,
            length,
            mime: self.mime,
        }))
    }

    fn response(self: &Arc<Self>, range: Option<&str>) -> ResponseBox {
        let mut headers = vec![
            header("Content-Type", self.mime),
            header("Accept-Ranges", "bytes"),
        ];
        let (status, start, end) = if let Some(range) = range {
            let ranges = http_range_header::parse_range_header(range)
                .and_then(|r| r.validate(self.length))
                .unwrap_or_default();
            let [r] = ranges.as_slice() else {
                return Response::empty(416)
                    .with_header(header("Content-Range", &format!("bytes */{}", self.length)))
                    .boxed();
            };
            let (start, end) = (*r.start(), *r.end());
            headers.push(header(
                "Content-Range",
                &format!("bytes {start}-{end}/{}", self.length),
            ));
            (206, start, end)
        } else {
            (200, 0, self.length - 1)
        };
        let count = end - start + 1;
        let reader = Stream {
            audio: self.clone(),
            pos: start,
        };
        Response::new(
            StatusCode(status),
            headers,
            reader.take(count),
            Some(count as usize),
            None,
        )
        .with_chunked_threshold(usize::MAX)
        .boxed()
    }
}

// One pinned file survives atomic replacement. Independent browser requests can
// seek without racing the file cursor or holding its lock while writing to TCP.
struct Stream {
    audio: Arc<Audio>,
    pos: u64,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let header = &self.audio.prefix;
        let n = if self.pos < header.len() as u64 {
            (&header[self.pos as usize..]).read(buf)?
        } else {
            let mut file = self
                .audio
                .file
                .lock()
                .map_err(|_| io::Error::other("audio lock poisoned"))?;
            file.seek(SeekFrom::Start(self.pos - header.len() as u64))?;
            file.read(buf)?
        };
        self.pos += n as u64;
        Ok(n)
    }
}

// A virtual RIFF header makes checkpoint PCM seekable without transcoding or
// copying the audio. The RIFF size field is limited to 32 bits.
fn wav_header(bytes: u64) -> Result<Vec<u8>> {
    ensure!(
        bytes <= u64::from(u32::MAX - 36),
        "checkpoint exceeds the WAV size limit. Listen to the rendered M4B instead"
    );
    let rate = SR as u32;
    let mut header = Vec::with_capacity(44);
    header.extend(b"RIFF");
    header.extend((bytes as u32 + 36).to_le_bytes());
    header.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    header.extend(rate.to_le_bytes());
    header.extend((rate * 2).to_le_bytes());
    header.extend(b"\x02\0\x10\0data");
    header.extend((bytes as u32).to_le_bytes());
    Ok(header)
}

fn header(key: &str, value: &str) -> Header {
    Header::from_bytes(key, value).expect("static HTTP header or numeric byte range")
}

fn content<T: AsRef<[u8]> + Send + 'static>(mime: &str, body: T) -> ResponseBox {
    let size = body.as_ref().len();
    Response::new(
        StatusCode(200),
        vec![header("Content-Type", mime)],
        Cursor::new(body),
        Some(size),
        None,
    )
    .boxed()
}

struct Player {
    host: String,
    base: String,
    audio: Arc<Audio>,
    playlist: Mutex<Playlist>,
}

impl Player {
    fn bookmark(&self, req: &mut Request) -> Result<ResponseBox> {
        match req.method() {
            Method::Get | Method::Head => Ok(content(
                "application/json",
                self.playlist.lock().unwrap().bookmark.read()?,
            )),
            Method::Put => {
                let Some(size @ 1..=256) = req.body_length() else {
                    return Ok(Response::empty(413).boxed());
                };
                let mut body = vec![0; size];
                req.as_reader().read_exact(&mut body)?;
                let store = &mut self.playlist.lock().unwrap().bookmark;
                let Some(update) = store.parse(&body) else {
                    return Ok(Response::empty(400).boxed());
                };
                store.save(update)?;
                Ok(Response::empty(204).boxed())
            }
            _ => Ok(Response::empty(405)
                .with_header(header("Allow", "GET, HEAD, PUT"))
                .boxed()),
        }
    }

    fn media(&self, route: &str, range: Option<&str>) -> Result<ResponseBox> {
        let mut playlist = self.playlist.lock().unwrap();
        let Playlist { pages, bookmark } = &mut *playlist;
        let invalid = || Response::empty(404).boxed();
        match pages {
            Pages::Fixed(json) => Ok(match route {
                "book.json" => content("application/json", json.clone()),
                "audio" => self.audio.response(range),
                _ => invalid(),
            }),
            Pages::Growing(live) => {
                let (path, query) = route.split_once('?').unwrap_or((route, ""));
                let parameter = |key| query.strip_prefix(key)?.parse::<usize>().ok();
                match path {
                    "book.json" => {
                        let after = if query.is_empty() {
                            0
                        } else if let Some(n) = parameter("after=") {
                            n
                        } else {
                            return Ok(invalid());
                        };
                        live.refresh(&mut self.audio.file.lock().unwrap(), bookmark)?;
                        if after > live.units() {
                            return Ok(invalid());
                        }
                        if !query.is_empty() && after == live.units() {
                            return Ok(Response::empty(204).boxed());
                        }
                        Ok(content("application/json", live.json(after)?))
                    }
                    "audio" => {
                        let units = parameter("units=");
                        if !query.is_empty() && units.is_none() {
                            return Ok(invalid());
                        }
                        let Some(bytes) = live.bytes(units) else {
                            return Ok(invalid());
                        };
                        Ok(self.audio.snapshot(bytes)?.response(range))
                    }
                    _ => Ok(invalid()),
                }
            }
        }
    }

    fn route(&self, req: &mut Request) -> ResponseBox {
        let get = |key| {
            req.headers()
                .iter()
                .find(|h| h.field.equiv(key))
                .map(|h| h.value.as_str())
        };
        if get("Host") != Some(self.host.as_str()) {
            return Response::empty(403).boxed();
        }
        let route = req.url().strip_prefix(&self.base);
        if route == Some("bookmark") {
            if get("Origin").is_some_and(|s| s != format!("http://{}", self.host)) {
                return Response::empty(403).boxed();
            }
            return self.bookmark(req).unwrap_or_else(|err| {
                eprintln!("Bookmark unavailable: {err:#}");
                Response::empty(500).boxed()
            });
        }
        if !matches!(req.method(), Method::Get | Method::Head) {
            return Response::empty(405)
                .with_header(header("Allow", "GET, HEAD"))
                .boxed();
        }
        match route {
            Some("") => content(
                "text/html; charset=utf-8",
                include_bytes!("index.html").as_slice(),
            ),
            Some("player.js") => content(
                "text/javascript; charset=utf-8",
                include_bytes!("player.js").as_slice(),
            ),
            Some("style.css") => content(
                "text/css; charset=utf-8",
                include_bytes!("style.css").as_slice(),
            ),
            Some(path) => self.media(path, get("Range")).unwrap_or_else(|error| {
                eprintln!("Playback unavailable: {error:#}");
                Response::empty(500).boxed()
            }),
            None => Response::empty(404).boxed(),
        }
    }

    fn handle(&self, mut req: Request) {
        let response = self
            .route(&mut req)
            .with_header(header("Cache-Control", "no-store"))
            .with_header(header("Referrer-Policy", "same-origin"))
            .with_header(header("X-Content-Type-Options", "nosniff"))
            .with_header(header("Cross-Origin-Resource-Policy", "same-origin"))
            .with_header(header(
                "Content-Security-Policy",
                "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'",
            ));
        // Seeking routinely cancels an in-flight range response.
        let _ = req.respond(response);
    }
}

pub(super) fn start(
    audio: Audio,
    playlist: Playlist,
    port: u16,
    launch: bool,
) -> Result<std::thread::JoinHandle<()>> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).context("bind local player")?;
    let host = socket.local_addr()?.to_string();
    let server = Server::from_listener(socket, None).map_err(anyhow::Error::from_boxed)?;
    let mut key = [0; 16];
    getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("create listening URL: {e}"))?;
    let base = format!("/{:032x}/", u128::from_le_bytes(key));
    let url = format!("http://{host}{base}");
    let player = Player {
        host,
        base,
        audio: Arc::new(audio),
        playlist: Mutex::new(playlist),
    };
    println!("{url}");
    io::stdout().flush()?;
    if launch {
        if let Err(error) = open::that_detached(&url) {
            eprintln!("Could not open the browser ({error}). Open the URL above.");
        }
    }
    Ok(std::thread::spawn(move || {
        std::thread::scope(|scope| {
            // A paused media transfer must not prevent a new seek or page load.
            for _ in 0..4 {
                scope.spawn(|| {
                    for req in server.incoming_requests() {
                        player.handle(req);
                    }
                });
            }
        })
    }))
}
