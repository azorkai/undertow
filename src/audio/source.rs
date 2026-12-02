//! Audio bytes from a server: a seekable `MediaSource` on top of HTTP Range requests, with a
//! read-ahead thread so decoding never waits for a single network read.
//!
//! * The first request asks for `Range: bytes=0-`. A `206` (or `Accept-Ranges: bytes`) means the
//!   file can be seeked; a seek then opens a new request at the new offset.
//! * Transcoded streams have no length and cannot seek (the server produces them on the fly).
//! * A dropped connection is retried from the current offset (twice) when the file is seekable.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, sync_channel};

use anyhow::{Context as _, Result, bail};
use symphonia::core::io::MediaSource;

use crate::model::StreamSpec;
use crate::net;

const CHUNK: usize = 64 * 1024;
/// A forward seek this short is served by reading and discarding instead of reconnecting.
const SKIP_LIMIT: u64 = 256 * 1024;

enum Msg {
    Data(Vec<u8>),
    End,
    Err(String),
}

pub struct HttpSource {
    url: String,
    headers: Vec<(String, String)>,
    len: Option<u64>,
    seekable: bool,
    read_ahead_chunks: usize,
    /// Logical position of the next byte `read` returns.
    pos: u64,
    /// Only the reading thread touches it; the mutex just makes the type `Sync` for symphonia.
    rx: Mutex<Receiver<Msg>>,
    cur: Vec<u8>,
    off: usize,
    ended: bool,
    retries: u32,
}

struct Opened {
    reader: Box<dyn Read + Send>,
    /// Status 206.
    partial: bool,
    total: Option<u64>,
    accepts_ranges: bool,
}

fn request(url: &str, headers: &[(String, String)], start: Option<u64>) -> Result<Opened> {
    let mut req = net::stream_agent(url).get(url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    if let Some(s) = start {
        req = req.header("Range", format!("bytes={s}-"));
    }
    let resp = req
        .call()
        .with_context(|| format!("could not open the stream {}", net::redact(url)))?;
    let status = resp.status().as_u16();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if status != 200 && status != 206 {
        match status {
            401 | 403 => bail!("The server refused the stream (HTTP {status}). Sign in again"),
            404 => bail!("The server has no such file (HTTP 404)"),
            _ => bail!("The server answered the stream request with HTTP {status}"),
        }
    }
    let total = if status == 206 {
        header("content-range")
            .and_then(|v| v.rsplit('/').next().map(str::to_string))
            .and_then(|t| t.trim().parse::<u64>().ok())
    } else {
        header("content-length").and_then(|v| v.trim().parse::<u64>().ok())
    };
    let accepts_ranges = header("accept-ranges").is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
    Ok(Opened {
        reader: Box::new(resp.into_body().into_reader()),
        partial: status == 206,
        total,
        accepts_ranges,
    })
}

fn spawn_reader(mut reader: Box<dyn Read + Send>, chunks: usize) -> Receiver<Msg> {
    let (tx, rx) = sync_channel::<Msg>(chunks.max(2));
    let spawned = std::thread::Builder::new()
        .name("undertow-net".into())
        .spawn(move || {
            let mut tmp = vec![0u8; CHUNK];
            loop {
                match reader.read(&mut tmp) {
                    Ok(0) => {
                        let _ = tx.send(Msg::End);
                        break;
                    }
                    Ok(n) => {
                        if tx.send(Msg::Data(tmp[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Msg::Err(e.to_string()));
                        break;
                    }
                }
            }
        });
    if let Err(e) = spawned {
        // Could not start a thread: report it through the channel the reader would have used.
        let (tx2, rx2) = sync_channel::<Msg>(1);
        let _ = tx2.send(Msg::Err(format!("cannot start the network thread: {e}")));
        return rx2;
    }
    rx
}

impl HttpSource {
    /// Open a stream. `read_ahead` is how many bytes may be fetched ahead of the decoder.
    pub fn open(spec: &StreamSpec, read_ahead: usize) -> Result<Self> {
        let chunks = (read_ahead / CHUNK).clamp(16, 512);
        let opened = if spec.transcoded {
            request(&spec.url, &spec.headers, None)?
        } else {
            request(&spec.url, &spec.headers, Some(0))?
        };
        let seekable = !spec.transcoded && (opened.partial || opened.accepts_ranges);
        let len = if spec.transcoded { None } else { opened.total };
        Ok(Self {
            url: spec.url.clone(),
            headers: spec.headers.clone(),
            len,
            seekable,
            read_ahead_chunks: chunks,
            pos: 0,
            rx: Mutex::new(spawn_reader(opened.reader, chunks)),
            cur: Vec::new(),
            off: 0,
            ended: false,
            retries: 0,
        })
    }

    fn reconnect(&mut self, target: u64) -> io::Result<()> {
        let opened = request(&self.url, &self.headers, Some(target))
            .map_err(|e| io::Error::other(e.to_string()))?;
        if target > 0 && !opened.partial {
            return Err(io::Error::other("the server ignored the byte range"));
        }
        *self.rx.get_mut().unwrap_or_else(|e| e.into_inner()) =
            spawn_reader(opened.reader, self.read_ahead_chunks);
        self.cur.clear();
        self.off = 0;
        self.ended = false;
        self.pos = target;
        Ok(())
    }

    fn at_eof(&self) -> bool {
        self.len.is_some_and(|l| self.pos >= l)
    }
}

impl Read for HttpSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.off >= self.cur.len() {
            if self.ended {
                return Ok(0);
            }
            let got = self.rx.get_mut().unwrap_or_else(|e| e.into_inner()).recv();
            match got {
                Ok(Msg::Data(v)) => {
                    self.cur = v;
                    self.off = 0;
                }
                Ok(Msg::End) | Err(_) => {
                    self.ended = true;
                    self.cur.clear();
                    self.off = 0;
                    // A stream that ends early is a dropped connection: try to continue.
                    if self.seekable && !self.at_eof() && self.len.is_some() && self.retries < 2 {
                        self.retries += 1;
                        let at = self.pos;
                        self.reconnect(at)?;
                        continue;
                    }
                    return Ok(0);
                }
                Ok(Msg::Err(m)) => {
                    self.ended = true;
                    if self.seekable && !self.at_eof() && self.retries < 2 {
                        self.retries += 1;
                        let at = self.pos;
                        self.reconnect(at)?;
                        continue;
                    }
                    return Err(io::Error::other(m));
                }
            }
        }
        let n = buf.len().min(self.cur.len() - self.off);
        buf[..n].copy_from_slice(&self.cur[self.off..self.off + n]);
        self.off += n;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target: i128 = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
            SeekFrom::End(d) => match self.len {
                Some(l) => l as i128 + d as i128,
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "the stream length is unknown",
                    ));
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before the start",
            ));
        }
        let target = target as u64;
        if target == self.pos {
            return Ok(target);
        }
        // Inside the chunk we already hold.
        let chunk_start = self.pos - self.off as u64;
        if target >= chunk_start && target <= chunk_start + self.cur.len() as u64 {
            self.off = (target - chunk_start) as usize;
            self.pos = target;
            return Ok(target);
        }
        // A short hop forward: read through it.
        if target > self.pos && target - self.pos <= SKIP_LIMIT && !self.ended {
            let mut left = target - self.pos;
            let mut sink = [0u8; 8192];
            while left > 0 {
                let want = (left as usize).min(sink.len());
                let n = self.read(&mut sink[..want])?;
                if n == 0 {
                    break;
                }
                left -= n as u64;
            }
            return Ok(self.pos);
        }
        if !self.seekable {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this stream cannot seek",
            ));
        }
        if self.len.is_some_and(|l| target >= l) {
            // Positioned at (or past) the end: nothing more to read.
            let (_tx, rx) = sync_channel::<Msg>(1);
            *self.rx.get_mut().unwrap_or_else(|e| e.into_inner()) = rx;
            self.cur.clear();
            self.off = 0;
            self.ended = true;
            self.pos = target;
            return Ok(target);
        }
        self.retries = 0;
        self.reconnect(target)?;
        Ok(target)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

#[cfg(test)]
pub mod testserver {
    //! A tiny local HTTP server with Range support, for tests that need real sockets.

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct Server {
        pub url: String,
        pub requests: Arc<AtomicUsize>,
    }

    /// Serve `data` at `/file`. With `ranges` false the server ignores `Range` and always sends
    /// the whole body with status 200.
    pub fn serve(data: Vec<u8>, ranges: bool) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, Ordering::SeqCst);
                let data = data.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut range: Option<u64> = None;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        let l = line.to_ascii_lowercase();
                        if let Some(v) = l.strip_prefix("range: bytes=") {
                            range = v.trim().trim_end_matches('-').parse().ok();
                        }
                    }
                    let total = data.len() as u64;
                    let head = match (ranges, range) {
                        (true, Some(start)) if start < total => {
                            let body = &data[start as usize..];
                            let h = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                total - 1,
                                body.len()
                            );
                            let _ = stream.write_all(h.as_bytes());
                            let _ = stream.write_all(body);
                            return;
                        }
                        (true, Some(_)) => format!(
                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        _ => format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n{}Connection: close\r\n\r\n",
                            if ranges {
                                "Accept-Ranges: bytes\r\n"
                            } else {
                                ""
                            }
                        ),
                    };
                    let _ = stream.write_all(head.as_bytes());
                    if !head.starts_with("HTTP/1.1 416") {
                        let _ = stream.write_all(&data);
                    }
                });
            }
        });
        Server {
            url: format!("http://127.0.0.1:{port}/file"),
            requests,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::testserver::serve;
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    fn spec(url: &str, transcoded: bool) -> StreamSpec {
        StreamSpec {
            url: url.into(),
            headers: vec![],
            transcoded,
            suffix: "flac".into(),
        }
    }

    #[test]
    fn reads_the_whole_file() {
        let d = data(300_000);
        let s = serve(d.clone(), true);
        let mut src = HttpSource::open(&spec(&s.url, false), 1 << 20).unwrap();
        assert_eq!(src.byte_len(), Some(300_000));
        assert!(src.is_seekable());
        let mut out = Vec::new();
        src.read_to_end(&mut out).unwrap();
        assert_eq!(out, d);
    }

    #[test]
    fn seeks_with_range_requests() {
        let d = data(2_000_000);
        let s = serve(d.clone(), true);
        let mut src = HttpSource::open(&spec(&s.url, false), 1 << 20).unwrap();
        let mut b = [0u8; 16];
        src.seek(SeekFrom::Start(1_500_000)).unwrap();
        src.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &d[1_500_000..1_500_016]);
        src.seek(SeekFrom::Start(10)).unwrap();
        src.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &d[10..26]);
        src.seek(SeekFrom::End(-16)).unwrap();
        src.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &d[d.len() - 16..]);
        assert_eq!(src.read(&mut b).unwrap(), 0);
        assert!(s.requests.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn short_forward_seek_does_not_reconnect() {
        let d = data(400_000);
        let s = serve(d.clone(), true);
        let mut src = HttpSource::open(&spec(&s.url, false), 1 << 20).unwrap();
        let mut b = [0u8; 8];
        src.read_exact(&mut b).unwrap();
        src.seek(SeekFrom::Start(100_000)).unwrap();
        src.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &d[100_000..100_008]);
        assert_eq!(s.requests.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn transcoded_streams_do_not_seek_backwards() {
        let d = data(500_000);
        let s = serve(d, false);
        let mut src = HttpSource::open(&spec(&s.url, true), 1 << 20).unwrap();
        assert!(!src.is_seekable());
        assert_eq!(src.byte_len(), None);
        let mut b = [0u8; 4];
        src.read_exact(&mut b).unwrap();
        // Back inside the buffered chunk still works (the decoder probes this way) ...
        assert!(src.seek(SeekFrom::Start(0)).is_ok());
        // ... far away does not.
        assert!(src.seek(SeekFrom::Start(450_000)).is_err());
    }

    #[test]
    fn a_server_that_ignores_ranges_still_plays() {
        let d = data(100_000);
        let s = serve(d.clone(), false);
        let mut src = HttpSource::open(&spec(&s.url, false), 1 << 20).unwrap();
        assert!(!src.is_seekable());
        let mut out = Vec::new();
        src.read_to_end(&mut out).unwrap();
        assert_eq!(out, d);
    }

    #[test]
    fn http_errors_are_explained() {
        let s = serve(vec![], true);
        // Empty file: a Range request past the end is answered 416.
        let err = HttpSource::open(&spec(&s.url, false), 1 << 20)
            .err()
            .unwrap();
        assert!(err.to_string().contains("416"), "{err}");
    }
}
