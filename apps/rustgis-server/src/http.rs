//! HTTP/1.1 on the standard library's sockets, with `httparse` for request heads: one thread per
//! connection, up to a limit. Every request is hostile: heads, bodies, forms and parts are
//! bounded, and a request that can't be read ends its connection.
//!
//! No TLS: a server others reach stands behind a proxy that has it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 64 << 10;
const MAX_HEADERS: usize = 100;
/// Largest request body: an edit with its attachments.
pub const MAX_BODY: usize = 64 << 20;
/// Most the bodies being received and answered may hold together, whoever sends them.
const MAX_BODIES: usize = 256 << 20;
const MAX_CONNECTIONS: usize = 256;
const IDLE: Duration = Duration::from_secs(20);
/// Longest one request may take to arrive, so a client sending a byte at a time holds nothing.
const ARRIVAL: Duration = Duration::from_secs(120);
/// Answers at least this long are compressed for a client that takes gzip.
const COMPRESS_FROM: usize = 1024;

/// One part of a `multipart/form-data` body that is a file.
#[derive(Clone, Debug, Default)]
pub struct Upload {
    pub name: String,
    pub file_name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Request {
    pub method: String,
    /// The path, decoded, without the query.
    pub path: String,
    pub headers: HashMap<String, String>,
    /// The query's parameters, then a form body's, by name in lower case.
    pub params: HashMap<String, String>,
    /// The query's parameters as they came, in order.
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub uploads: Vec<Upload>,
    pub keep_alive: bool,
}

impl Request {
    /// A parameter by name in any case, when it is given and not empty.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(&name.to_ascii_lowercase()).map(String::as_str).filter(|v| !v.trim().is_empty())
    }

    pub fn flag(&self, name: &str) -> bool {
        self.param(name).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    /// The server's address as the client wrote it, for links: a proxy's `X-Forwarded-Proto` and
    /// `X-Forwarded-Host` first, when the server was told to trust one.
    pub fn base(&self, trust_proxy: bool) -> String {
        let forwarded = |name: &str| self.header(name).filter(|_| trust_proxy).and_then(|v| v.split(',').next()).map(str::trim);
        let host = forwarded("x-forwarded-host").or_else(|| self.header("host")).unwrap_or("localhost");
        // Only what a host may hold: it goes into every link of an answer.
        let host: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || ".-:[]_".contains(*c)).take(255).collect();
        let scheme = if forwarded("x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https")) { "https" } else { "http" };
        format!("{scheme}://{host}")
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Response {
        Response { status, content_type: content_type.into(), headers: Vec::new(), body: body.into() }
    }

    pub fn json(value: &serde_json::Value) -> Response {
        Response::new(200, "application/json; charset=utf-8", value.to_string())
    }

    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Response {
        self.headers.push((name, value.into()));
        self
    }
}

fn hex(b: u8) -> Option<u8> {
    char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok())
}

/// Percent-decoding; `+` is a space in a query or a form. Bytes that aren't UTF-8 are replaced.
pub fn decode(text: &str, plus: bool) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while let Some(&b) = bytes.get(i) {
        let pair = bytes.get(i + 1).copied().and_then(hex).zip(bytes.get(i + 2).copied().and_then(hex));
        match (b, pair) {
            (b'%', Some((high, low))) => {
                out.push(high << 4 | low);
                i += 2;
            }
            (b'+', _) if plus => out.push(b' '),
            _ => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encoding of one path segment or query value.
pub fn encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        out
    })
}

/// A query's or a form's parameters, at most 1,000.
fn pairs(text: &str) -> Vec<(String, String)> {
    let split = |p: &str| p.split_once('=').map_or_else(|| (decode(p, true), String::new()), |(k, v)| (decode(k, true), decode(v, true)));
    text.split('&').filter(|p| !p.is_empty()).take(1000).map(split).collect()
}

/// A header's parameter: `boundary` of `multipart/form-data; boundary=x`.
fn header_param(value: &str, name: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().trim_matches('"').to_string())
    })
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack.get(from..)?.windows(needle.len().max(1)).position(|w| w == needle).map(|at| at + from)
}

/// The parts of a `multipart/form-data` body: plain ones as parameters, files as uploads.
fn multipart(body: &[u8], boundary: &str) -> (Vec<(String, String)>, Vec<Upload>) {
    let (mut fields, mut files) = (Vec::new(), Vec::new());
    let mark = format!("--{boundary}").into_bytes();
    let next_mark = format!("\r\n--{boundary}").into_bytes();
    let Some(first) = find(body, &mark, 0).filter(|_| !boundary.is_empty()) else { return (fields, files) };
    let mut at = first + mark.len();
    while fields.len() + files.len() < 200 && body.get(at..at + 2) == Some(b"\r\n") {
        let Some(head_end) = find(body, b"\r\n\r\n", at) else { break };
        let Some(end) = find(body, &next_mark, head_end + 2) else { break };
        let head = String::from_utf8_lossy(body.get(at..head_end).unwrap_or_default()).into_owned();
        let bytes = body.get(head_end + 4..end).unwrap_or_default().to_vec();
        let line = |name: &str| {
            head.lines()
                .find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()))
        };
        let disposition = line("content-disposition").unwrap_or_default();
        let name = header_param(&disposition, "name").unwrap_or_default();
        match header_param(&disposition, "filename") {
            Some(file_name) => {
                let content_type = line("content-type").unwrap_or_else(|| "application/octet-stream".into());
                files.push(Upload { name, file_name, content_type, bytes });
            }
            None => fields.push((name, String::from_utf8_lossy(&bytes).into_owned())),
        }
        at = end + next_mark.len();
    }
    (fields, files)
}

/// Why a connection ends without an answer, or with one.
enum Stop {
    Closed,
    Refused(u16, &'static str),
}

/// A share of [`MAX_BODIES`], given back when it is dropped.
struct Room {
    all: Arc<AtomicUsize>,
    mine: usize,
}

impl Room {
    fn take(&mut self, bytes: usize) -> Result<(), Stop> {
        self.mine += bytes;
        if self.all.fetch_add(bytes, Ordering::SeqCst) + bytes > MAX_BODIES {
            return Err(Stop::Refused(503, "the server is receiving too much at once: try again"));
        }
        Ok(())
    }

    fn give_back(&mut self) {
        self.all.fetch_sub(std::mem::take(&mut self.mine), Ordering::SeqCst);
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.give_back();
    }
}

struct Connection {
    stream: TcpStream,
    /// What the request at hand takes of the room for bodies.
    room: Room,
    /// Bytes read past the request before.
    held: Vec<u8>,
}

impl Connection {
    fn more(&mut self, deadline: Instant) -> Result<(), Stop> {
        if Instant::now() > deadline {
            return Err(Stop::Closed);
        }
        let mut chunk = [0u8; 16 << 10];
        let n = self.stream.read(&mut chunk).map_err(|_| Stop::Closed)?;
        if n == 0 {
            return Err(Stop::Closed);
        }
        self.held.extend_from_slice(chunk.get(..n).unwrap_or_default());
        Ok(())
    }

    /// Takes the first `n` bytes, reading until they are here.
    fn take(&mut self, n: usize, deadline: Instant) -> Result<Vec<u8>, Stop> {
        while self.held.len() < n {
            self.more(deadline)?;
        }
        let rest = self.held.split_off(n);
        Ok(std::mem::replace(&mut self.held, rest))
    }

    fn line(&mut self, deadline: Instant) -> Result<String, Stop> {
        loop {
            if let Some(at) = find(&self.held, b"\r\n", 0) {
                let line = self.take(at + 2, deadline)?;
                return Ok(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            if self.held.len() > 8 << 10 {
                return Err(Stop::Refused(400, "a chunk's size line is too long"));
            }
            self.more(deadline)?;
        }
    }

    fn chunked(&mut self, deadline: Instant) -> Result<Vec<u8>, Stop> {
        let mut body = Vec::new();
        loop {
            let line = self.line(deadline)?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let size = usize::from_str_radix(size, 16).map_err(|_| Stop::Refused(400, "a chunk's size isn't a number"))?;
            if size > MAX_BODY || body.len() + size > MAX_BODY {
                return Err(Stop::Refused(413, "the request is too large"));
            }
            self.room.take(size)?;
            if size == 0 {
                // Trailers, up to the empty line.
                for _ in 0..MAX_HEADERS {
                    if self.line(deadline)?.is_empty() {
                        return Ok(body);
                    }
                }
                return Err(Stop::Refused(400, "too many trailers"));
            }
            body.extend(self.take(size, deadline)?);
            self.take(2, deadline)?;
        }
    }

    fn request(&mut self) -> Result<Request, Stop> {
        // A connection waiting between requests isn't one arriving: each read has its own limit.
        if self.held.is_empty() {
            self.more(Instant::now() + IDLE)?;
        }
        let deadline = Instant::now() + ARRIVAL;
        let (mut request, head_length) = loop {
            let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut parsed = httparse::Request::new(&mut headers);
            match parsed.parse(&self.held) {
                Ok(httparse::Status::Complete(n)) => {
                    let target = parsed.path.unwrap_or("/");
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let mut request = Request {
                        method: parsed.method.unwrap_or("GET").to_ascii_uppercase(),
                        path: decode(path, false),
                        query: pairs(query),
                        keep_alive: parsed.version == Some(1),
                        ..Request::default()
                    };
                    for h in parsed.headers.iter() {
                        let name = h.name.to_ascii_lowercase();
                        // Two lengths, or a length and chunks, is how requests are smuggled past a proxy.
                        if name == "content-length" && request.headers.contains_key(&name) {
                            return Err(Stop::Refused(400, "two Content-Length headers"));
                        }
                        request.headers.insert(name, String::from_utf8_lossy(h.value).trim().to_string());
                    }
                    break (request, n);
                }
                Ok(httparse::Status::Partial) if self.held.len() < MAX_HEAD => self.more(deadline)?,
                Ok(httparse::Status::Partial) => return Err(Stop::Refused(431, "the request's headers are too large")),
                Err(_) => return Err(Stop::Refused(400, "that isn't HTTP/1.1")),
            }
        };
        self.take(head_length, deadline)?;
        if request.header("connection").is_some_and(|c| c.to_ascii_lowercase().contains("close")) {
            request.keep_alive = false;
        }
        let chunked = request.header("transfer-encoding").map(|t| t.eq_ignore_ascii_case("chunked"));
        let length = request.header("content-length").map(str::parse::<usize>);
        if request.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
            self.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").map_err(|_| Stop::Closed)?;
        }
        request.body = match (chunked, length) {
            (Some(true), None) => self.chunked(deadline)?,
            (Some(_), _) => return Err(Stop::Refused(400, "that transfer encoding isn't supported")),
            (None, Some(Ok(n))) if n <= MAX_BODY => {
                self.room.take(n)?;
                self.take(n, deadline)?
            }
            (None, Some(Ok(_))) => return Err(Stop::Refused(413, "the request is too large")),
            (None, Some(Err(_))) => return Err(Stop::Refused(400, "Content-Length isn't a number")),
            (None, None) => Vec::new(),
        };
        let mut given = request.query.clone();
        let kind = request.header("content-type").unwrap_or_default().to_string();
        if kind.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded") {
            given.extend(pairs(&String::from_utf8_lossy(&request.body)));
        } else if kind.to_ascii_lowercase().starts_with("multipart/form-data") {
            let (fields, files) = multipart(&request.body, &header_param(&kind, "boundary").unwrap_or_default());
            given.extend(fields);
            request.uploads = files;
        }
        request.params = given.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        Ok(request)
    }

    fn answer(&mut self, request: Option<&Request>, mut response: Response) -> bool {
        let keep = request.is_some_and(|r| r.keep_alive);
        let gzip = request.and_then(|r| r.header("accept-encoding")).is_some_and(|e| e.to_ascii_lowercase().contains("gzip"));
        let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status));
        let packed = ["image/", "application/zip"].iter().any(|t| response.content_type.starts_with(t));
        if gzip && response.body.len() >= COMPRESS_FROM && !packed {
            response.body = gzipped(&response.body);
            response.headers.push(("Content-Encoding", "gzip".into()));
        }
        response.headers.push(("Vary", "Accept-Encoding, Accept, Origin, Authorization".into()));
        response.headers.push(("X-Content-Type-Options", "nosniff".into()));
        response.headers.push(("Connection", if keep { "keep-alive" } else { "close" }.into()));
        if response.status != 204 {
            response.headers.push(("Content-Type", response.content_type.clone()));
            response.headers.push(("Content-Length", response.body.len().to_string()));
        }
        for (name, value) in &response.headers {
            // A value may hold a client's text: no line of its own.
            let value: String = value.chars().filter(|c| !c.is_control()).collect();
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let body = if request.is_some_and(|r| r.method == "HEAD") { &[][..] } else { &response.body };
        self.stream.write_all(head.as_bytes()).and_then(|()| self.stream.write_all(body)).is_ok() && keep
    }
}

/// `body` as a gzip member (RFC 1952).
fn gzipped(body: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    out.extend(miniz_oxide::deflate::compress_to_vec(body, 4));
    out.extend(crc32(body).to_le_bytes());
    out.extend((body.len() as u32).to_le_bytes());
    out
}

/// CRC-32 as gzip has it (reflected 0xEDB88320), four bits at a time.
fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 16] = [
        0,
        0x1db7_1064,
        0x3b6e_20c8,
        0x26d9_30ac,
        0x76dc_4190,
        0x6b6b_51f4,
        0x4db2_6158,
        0x5005_713c,
        0xedb8_8320,
        0xf00f_9344,
        0xd6d6_a3e8,
        0xcb61_b38c,
        0x9b64_c2b0,
        0x86d3_d2d4,
        0xa00a_e278,
        0xbdbd_f21c,
    ];
    let step = |crc: u32| TABLE.get((crc & 15) as usize).copied().unwrap_or(0) ^ (crc >> 4);
    !bytes.iter().fold(!0u32, |crc, &b| step(step(crc ^ u32::from(b))))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

type Handler = dyn Fn(&Request) -> Response + Send + Sync;

/// Answers connections on `listener` with `handler` until `stop`.
pub fn serve(listener: &TcpListener, stop: &AtomicBool, handler: &Arc<Handler>) {
    let open = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else {
            // Out of file handles, mostly: a pause lets some close.
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        let timeouts = stream.set_read_timeout(Some(IDLE)).and_then(|()| stream.set_write_timeout(Some(ARRIVAL)));
        if timeouts.and_then(|()| stream.set_nodelay(true)).is_err() {
            continue;
        }
        let mut connection = Connection { stream, room: Room { all: bodies.clone(), mine: 0 }, held: Vec::new() };
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::SeqCst);
            connection.answer(None, Response::new(503, "text/plain", "too many connections"));
            continue;
        }
        let (handler, counted) = (handler.clone(), open.clone());
        let work = move || {
            loop {
                match connection.request() {
                    Ok(request) => {
                        // The last resort: a panic costs its request an answer, not the server a thread.
                        let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(&request)));
                        let response = answered.unwrap_or_else(|_| Response::new(500, "text/plain", "the server failed"));
                        let going = connection.answer(Some(&request), response);
                        drop(request);
                        connection.room.give_back();
                        if !going {
                            break;
                        }
                    }
                    Err(Stop::Refused(status, why)) => {
                        connection.answer(None, Response::new(status, "text/plain", why));
                        break;
                    }
                    Err(Stop::Closed) => break,
                }
            }
            counted.fetch_sub(1, Ordering::SeqCst);
        };
        if std::thread::Builder::new().name("request".into()).spawn(work).is_err() {
            // The connection went with the closure.
            open.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_decodes_and_encodes() {
        assert_eq!(decode("a%20b+c%C3%A9%zz%", true), "a b cé%zz%");
        assert_eq!(decode("a+b", false), "a+b");
        assert_eq!(decode(&encode("é /?&+=%"), true), "é /?&+=%");
    }

    #[test]
    fn gzip_reads_back() {
        let body = b"RustGIS ".repeat(500);
        assert_eq!(rustgis_tiles::mvt::gunzip_within(&gzipped(&body), 1 << 20).unwrap(), body);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn a_multipart_body_gives_fields_and_files_and_a_cut_one_gives_what_came() {
        let body = b"--x\r\nContent-Disposition: form-data; name=\"f\"\r\n\r\njson\r\n--x\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n\x89P\r\nNG\r\n--x--\r\n";
        let (fields, files) = multipart(body, "x");
        assert_eq!(fields, [("f".to_string(), "json".to_string())]);
        assert_eq!((files[0].file_name.as_str(), files[0].bytes.as_slice()), ("a.png", &b"\x89P\r\nNG"[..]));
        for cut in 0..body.len() {
            multipart(&body[..cut], "x");
        }
        assert!(multipart(body, "").0.is_empty());
    }
}
