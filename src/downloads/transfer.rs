//! The transfer engine: one file over several connections at once, with vget's numbers. The first
//! request asks for the first chunk with a Range header: a 206 answer gives the file's size and
//! says the server does ranges, so the file is cut into chunks of 8 MB, fetched by a pool of
//! workers (12 streams by default: over HTTP/2 they share one connection, over HTTP/1.1 each has
//! its own) and written into a pre-sized `.part` file at their offsets by a writer thread. A
//! stream that the server redirected (to a CDN's node, say) asks there for its next chunks, on
//! the connection it has, and goes by the server again only when that address stops answering
//! (`fetch_range`). Which chunks are done is kept in `.part.json`, so a stopped download goes on
//! where it was. A chunk that fails is fetched again from the last byte written, up to ten times
//! with a growing pause, whatever the failure but the disk; a server that answers 200 to a range
//! gets one stream. Done, the `.part` file takes its name.
//!
//! The engine is async inside (http.rs: hyper on its own runtime) and blocking outside: `download`
//! runs the whole transfer on the caller's thread with `Http::block_on`, and reports progress to
//! the caller's closure from there.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CString, OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::Write as _;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::FileExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{AUTHORIZATION, RANGE};
use hyper::{Method, Request, Response, Version};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, mpsc, oneshot};

use super::http::{Failure, Http, Location};
use super::log;

/// Streams per file unless settings say otherwise: vget's 12. Measured against PikPak's CDN, 24
/// and 32 were no faster once the tail is taken, and every stream is a request more for a
/// server that answers 503 when pressed.
pub const DEFAULT_CONNECTIONS: usize = 12;
/// The most streams settings may ask for.
pub const MOST_CONNECTIONS: usize = 64;
/// A chunk: 8 MB, vget's, small enough that a failed one is cheap to fetch again.
const CHUNK_SIZE: u64 = 8 * 1024 * 1024;
/// Tries per chunk before the file is given up on; the count starts over whenever a try brought
/// some bytes.
const ATTEMPTS: u32 = 10;
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
const LONGEST_BACKOFF: Duration = Duration::from_secs(8);
/// How often progress is reported while the workers run.
const PROGRESS_TICK: Duration = Duration::from_millis(50);
/// A stream that brings nothing for this long is given up on, and the chunk tried again.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Writes waiting for the writer thread before the streams pause.
const WRITES_IN_FLIGHT: usize = 64;
/// A server that answers 429, 502, 503 or 504 is busy, not broken: PikPak does that while it
/// fetches a file from cold storage, and when it is pressed. Then every stream of the file that
/// has to ask the server pauses before it does (one that has the address of a node asks there,
/// `fetch_range`), and the file waits for the server this long before it is given up on; such
/// answers are not counted as tries.
const BUSY_PAUSE: Duration = Duration::from_secs(2);
const BUSY_PATIENCE: Duration = Duration::from_secs(5 * 60);
/// How many of the addresses a server redirected the streams to may refuse a later chunk, while
/// none has taken one, before the file's streams stop asking there (`Shared::addresses_hold`).
const ADDRESSES_TRIED: u32 = 3;
/// Room a volume must keep beyond a file: for the system, and for the files of a folder arriving
/// beside it. A file that cannot fit is refused before it fills the disk, not at its end.
const SPACE_MARGIN: u64 = 256 * 1024 * 1024;
/// A file of unknown size is checked against the room left this often, by bytes written (the
/// FTP engine checks every file this way, ftp.rs).
pub(crate) const SPACE_CHECK_EVERY: u64 = 256 * 1024 * 1024;

/// What the download folder is walked with (`Folder`): open(2)'s flags, and the calls that take
/// a folder's descriptor and a name, by the system.
mod sys {
    use std::os::raw::{c_char, c_int};

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub mod flags {
        pub const O_RDONLY: i32 = 0x0000;
        pub const O_RDWR: i32 = 0x0002;
        pub const O_NOFOLLOW: i32 = 0x0100;
        pub const O_CREAT: i32 = 0x0200;
        pub const O_TRUNC: i32 = 0x0400;
        pub const O_DIRECTORY: i32 = 0x0010_0000;
        pub const O_CLOEXEC: i32 = 0x0100_0000;
        /// mode_t.
        pub type Mode = u16;
    }

    /// Linux's values; the app is built for macOS (docs/architecture.md, Platforms).
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    pub mod flags {
        pub const O_RDONLY: i32 = 0;
        pub const O_RDWR: i32 = 2;
        pub const O_CREAT: i32 = 0o100;
        pub const O_TRUNC: i32 = 0o1000;
        pub const O_DIRECTORY: i32 = 0o200000;
        pub const O_NOFOLLOW: i32 = 0o400000;
        pub const O_CLOEXEC: i32 = 0o2000000;
        /// mode_t.
        pub type Mode = u32;
    }

    unsafe extern "C" {
        pub fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
        pub fn mkdirat(dirfd: c_int, path: *const c_char, mode: flags::Mode) -> c_int;
        pub fn renameat(from_dirfd: c_int, from: *const c_char, to_dirfd: c_int, to: *const c_char) -> c_int;
        pub fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int;
    }
}
/// How many streams a transfer may use: `count` per file, and a budget shared by every file of
/// a folder being downloaded at once, so that several files together use no more than one.
#[derive(Clone)]
pub struct Streams {
    pub count: usize,
    budget: Arc<Semaphore>,
}

impl Streams {
    pub fn new(count: usize) -> Streams {
        let count = count.clamp(1, MOST_CONNECTIONS);
        Streams { count, budget: Arc::new(Semaphore::new(count)) }
    }

    /// One of the budget's streams, held until the permit is dropped (sftp.rs's sessions).
    pub async fn acquire(&self) -> Result<tokio::sync::OwnedSemaphorePermit, Error> {
        self.budget.clone().acquire_owned().await.map_err(|_| Error::Cancelled)
    }
}

/// What the server speaks, for the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protocol {
    #[default]
    Unknown,
    Http1,
    Http2,
}

impl Protocol {
    fn of(version: Version) -> Protocol {
        match version {
            Version::HTTP_2 | Version::HTTP_3 => Protocol::Http2,
            _ => Protocol::Http1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Protocol::Unknown => "",
            Protocol::Http1 => "HTTP/1.1",
            Protocol::Http2 => "HTTP/2",
        }
    }
}

/// How far a transfer is: reported to the caller every 50 ms while bytes come, and when the
/// server says it is busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub protocol: Protocol,
    /// The HTTP status the server is answering with while it is busy (429, 503 …), or 0.
    pub waiting: u16,
}

/// Where a file is, and the account to get it with (webdav::Server::authorization).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub authorization: Option<String>,
}

impl Source {
    /// The address for the log: without an account in it, or a query (a CDN's signed link).
    fn shown(&self) -> String {
        log::shown(&self.url)
    }

    /// A GET of the file, or of `range` of it.
    fn request(&self, http: &Http, range: Option<&str>) -> Result<Request<Full<Bytes>>, Error> {
        let mut builder = http.request(Method::GET, &self.url);
        if let Some(authorization) = &self.authorization {
            builder = builder.header(AUTHORIZATION, authorization.as_str());
        }
        if let Some(range) = range {
            builder = builder.header(RANGE, range);
        }
        builder.body(Full::default()).map_err(|err| Error::Protocol(format!("bad address: {err}")))
    }

    /// A GET of `range` of the file at the address the server sent a stream to (`fetch_range`):
    /// the account goes along only where it went along with the redirect.
    fn request_at(&self, http: &Http, location: &Location, range: &str) -> Result<Request<Full<Bytes>>, Error> {
        let mut builder = http.request(Method::GET, &location.address.to_string()).header(RANGE, range);
        if location.with_account
            && let Some(authorization) = &self.authorization
        {
            builder = builder.header(AUTHORIZATION, authorization.as_str());
        }
        builder.body(Full::default()).map_err(|err| Error::Protocol(format!("bad address: {err}")))
    }

    /// The server's host, for the log.
    fn host(&self) -> String {
        self.url.parse::<hyper::Uri>().ok().and_then(|address| address.host().map(str::to_string)).unwrap_or_default()
    }
}

/// Why a file did not arrive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The user stopped it.
    Cancelled,
    Unauthorized,
    Forbidden,
    /// Any other HTTP error, such as 404.
    Status(u16),
    /// The connection could not be made, or closed before the end.
    Connection(String),
    /// The file could not be written.
    Disk(String),
    /// The server did not do what it said it would (a range ignored), or the address is bad.
    Protocol(String),
    /// The file is not there any more (FTP's 550, SFTP's no such file).
    Missing,
    /// An SSH server showed another key than the one the user trusted (sftp.rs). The key shown.
    KeyChanged(String),
    /// An SSH server not trusted yet showed its key (sftp.rs): the user is asked first. The key.
    KeyUnknown(String),
    /// The server would not take an upload, in its own words (remote::Error::Refused).
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Cancelled => write!(f, "cancelled"),
            Error::Refused(words) => write!(f, "the server refused: {words}"),
            Error::Unauthorized => write!(f, "the server refused the password (401)"),
            Error::Forbidden => write!(f, "the server refused access (403)"),
            Error::Status(code) => write!(f, "the server answered HTTP {code}"),
            Error::Connection(why) => write!(f, "the connection failed: {why}"),
            Error::Disk(why) => write!(f, "the file could not be written: {why}"),
            Error::Protocol(why) => write!(f, "{why}"),
            Error::Missing => write!(f, "the server has no such file"),
            Error::KeyChanged(_) => write!(f, "the server's key is not the one it showed before"),
            Error::KeyUnknown(_) => write!(f, "the server's key is not trusted yet"),
        }
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Connection(why) => Error::Connection(why),
            Failure::Timeout => Error::Connection("the server did not answer in time".into()),
            Failure::Redirect(why) => Error::Protocol(why),
        }
    }
}

fn disk(err: std::io::Error) -> Error {
    Error::Disk(err.to_string())
}

/// The error an HTTP status is, 401 and 403 told apart.
fn status_error(code: u16) -> Error {
    match code {
        401 => Error::Unauthorized,
        403 => Error::Forbidden,
        code => Error::Status(code),
    }
}

/// What the probe found out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// The file's size, when the server said.
    pub size: Option<u64>,
    /// The server answers a range with that range: several streams can share the file.
    pub ranges: bool,
    pub protocol: Protocol,
}

/// Which chunks of a `.part` file are there: `.part.json`, next to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    size: u64,
    chunk_size: u64,
    chunks: usize,
    done: Vec<bool>,
    /// The address the chunks came from, and the server's Last-Modified for it ("" when it gave
    /// none): a `.part` of another file of the same size, or of this file changed since, is not
    /// gone on from.
    source: String,
    modified: String,
}

impl State {
    /// Whether the state is this file's, as `source` and `modified` name it.
    fn is_of(&self, source: &str, modified: &str) -> bool {
        self.source == source && self.modified == modified
    }
}

/// What the workers of one file share.
struct Shared {
    /// Streams in flight across every file of the transfer (Streams::budget).
    budget: Arc<Semaphore>,
    /// The file's size, as the first answer said: every later answer must agree.
    total: u64,
    /// The parts still to fetch: every chunk not done, and what the first answer left of its.
    pending: Mutex<VecDeque<Part>>,
    /// Bytes handed to the writer so far, the done chunks of a resumed file counted.
    bytes: AtomicU64,
    /// A worker failed, or the user stopped the file: the others stop.
    abort: AtomicBool,
    failed: Mutex<Option<Error>>,
    /// The parts of chunks on their way, for the tail.
    parts: Mutex<Vec<Part>>,
    /// How many parts of each chunk are still on their way: the chunk is done when the last is.
    parts_left: Mutex<HashMap<usize, usize>>,
    /// The server said it is busy: when it did first, until when the streams hold back, and what
    /// it said.
    busy: Mutex<Busy>,
    /// An address the server sent a stream to answered when asked again, for a later chunk
    /// (`fetch_range`); and how many of them refused, for `addresses_hold`.
    held: AtomicBool,
    refusals: AtomicU32,
}

#[derive(Default, Clone, Copy)]
struct Busy {
    since: Option<Instant>,
    until: Option<Instant>,
    code: u16,
}

/// Whether an HTTP status means "busy, ask again in a moment".
fn is_busy(code: u16) -> bool {
    matches!(code, 429 | 502 | 503 | 504)
}

/// How long the streams hold back after a busy answer (next to nothing in the tests).
fn busy_pause() -> Duration {
    if cfg!(test) { Duration::from_millis(10) } else { BUSY_PAUSE }
}

/// How long a server must have been busy before the page says so: a 503 or two in passing is
/// nothing to tell the user about (vget tells of none); a file waiting on a cold server is.
fn busy_shown_after() -> Duration {
    if cfg!(test) { Duration::ZERO } else { Duration::from_secs(5) }
}

impl Shared {
    /// The first failure is the one reported; every failure stops the others.
    fn fail(&self, err: Error) {
        self.abort.store(true, Ordering::Relaxed);
        let mut failed = self.failed.lock().unwrap();
        if failed.is_none() {
            *failed = Some(err);
        }
    }

    /// A busy answer: every stream holds back a moment. Err when the server has been busy for
    /// longer than the file is worth waiting.
    fn note_busy(&self, code: u16) -> Result<(), Error> {
        let mut busy = self.busy.lock().unwrap();
        let now = Instant::now();
        let since = *busy.since.get_or_insert(now);
        busy.until = Some(now + busy_pause());
        busy.code = code;
        if now.duration_since(since) > BUSY_PATIENCE { Err(Error::Status(code)) } else { Ok(()) }
    }

    /// An answer that was not busy: the server is itself again.
    fn note_fine(&self) {
        *self.busy.lock().unwrap() = Busy::default();
    }

    /// Whether a stream asks again where the server sent it: until a few such addresses have
    /// refused and none has answered. A server may sign its links for one request each; then
    /// every chunk goes by the server, as it did before addresses were kept, at the price of
    /// these few requests.
    fn addresses_hold(&self) -> bool {
        self.held.load(Ordering::Relaxed) || self.refusals.load(Ordering::Relaxed) < ADDRESSES_TRIED
    }

    /// A stream got its bytes at the address it had: the file is coming, however busy the server
    /// is to the streams that ask it. They hold back as they did; the file is not given up on.
    fn note_flowing(&self) {
        self.busy.lock().unwrap().since = None;
    }

    /// The status a busy server keeps answering, once it has for a while; 0 otherwise.
    fn busy_code(&self) -> u16 {
        let busy = self.busy.lock().unwrap();
        match busy.since {
            Some(since) if since.elapsed() >= busy_shown_after() => busy.code,
            _ => 0,
        }
    }

    /// Hold back while the server is busy: before asking it, not a node whose address a stream has.
    async fn wait_if_busy(&self) -> Result<(), Error> {
        loop {
            let until = self.busy.lock().unwrap().until;
            match until {
                Some(until) if until > Instant::now() => wait((until - Instant::now()).min(PROGRESS_TICK), &self.abort).await?,
                _ => return Ok(()),
            }
        }
    }
}

/// A stretch of a chunk one stream fetches: from `offset`, which moves as bytes are written, up
/// to `stop`, which an idle stream moves down when it takes the rest.
struct Part {
    chunk: usize,
    offset: Arc<AtomicU64>,
    stop: Arc<AtomicU64>,
}

impl Part {
    fn new(chunk: usize, from: u64, to: u64) -> Part {
        Part { chunk, offset: Arc::new(AtomicU64::new(from)), stop: Arc::new(AtomicU64::new(to)) }
    }

    fn same(&self, other: &Part) -> bool {
        Arc::ptr_eq(&self.offset, &other.offset)
    }
}

impl Clone for Part {
    fn clone(&self) -> Part {
        Part { chunk: self.chunk, offset: self.offset.clone(), stop: self.stop.clone() }
    }
}

/// What the streams hand the writer thread: bytes for an offset, or word that a chunk's last
/// byte has been handed over, answered once it is on disk.
enum Write {
    Data { offset: u64, data: Bytes },
    Done { index: usize, ack: oneshot::Sender<()> },
}

/// Ask the server about the file: its size, and whether it does ranges (the form's test; a
/// download asks with its first chunk instead, `open_once`).
pub fn probe(http: &Http, source: &Source) -> Result<Probe, Error> {
    http.block_on(async {
        let mut response = http.send(source.request(http, Some("bytes=0-1"))?).await?;
        let protocol = Protocol::of(response.version());
        match response.status().as_u16() {
            206 => {
                let total = content_range_total(&response);
                // The two bytes, read to the body's end: a connection with its body read is kept.
                drain(response.body_mut(), 64).await;
                Ok(Probe { size: total, ranges: total.is_some(), protocol })
            }
            // 416: nothing to range over, the file is empty.
            416 => Ok(Probe { size: Some(0), ranges: true, protocol }),
            200 => Ok(Probe { size: content_length(&response), ranges: false, protocol }),
            code => Err(status_error(code)),
        }
    })
}

/// A transfer's first answer: what the probe found out, and the answer itself, whose body is the
/// first chunk (or the whole file, from a server without ranges), still to be read.
struct Head {
    probe: Probe,
    response: Response<Incoming>,
    /// Where the answer came from, when the server sent the request elsewhere.
    location: Option<Location>,
    /// Where the body's bytes start in the file, and where they end (exclusive).
    from: u64,
    to: u64,
}

/// The first request of a transfer asks for a whole chunk, not two bytes: its answer tells the
/// file's size and whether the server does ranges, as a probe would, and brings the first
/// chunk's bytes with it: one round trip less per file, a second on a server that takes a
/// second to answer. A stopped download asks for its first missing chunk instead.
async fn open_once(http: &Http, source: &Source, dest: &Path) -> Result<Head, Error> {
    let (from, to) = first_range(dest, &source.url);
    let started = Instant::now();
    let (response, location) = http.send_located(source.request(http, Some(&format!("bytes={from}-{}", to - 1)))?).await?;
    let protocol = Protocol::of(response.version());
    let status = response.status().as_u16();
    log::line(format!("first {}: {} {status} in {} ms", source.shown(), protocol.name(), started.elapsed().as_millis()));
    match status {
        206 => {
            let range = range_of(&response, from)?;
            let served = (range.last + 1).min(to);
            Ok(Head { probe: Probe { size: range.total, ranges: range.total.is_some(), protocol }, response, location, from, to: served })
        }
        // 416: nothing at `from`; the file is empty, or smaller than it was when it was stopped.
        416 => {
            let size = content_range_total(&response).unwrap_or(0);
            Ok(Head { probe: Probe { size: Some(size), ranges: true, protocol }, response, location, from, to: from })
        }
        200 => Ok(Head { probe: Probe { size: content_length(&response), ranges: false, protocol }, response, location, from: 0, to: 0 }),
        code => Err(status_error(code)),
    }
}

/// What the first request asks for: the first missing chunk of an earlier try of `dest` from the
/// same address, or the smallest chunk from the start.
fn first_range(dest: &Path, source: &str) -> (u64, u64) {
    if let Some(state) = read_state(&with_suffix(dest, ".part.json"))
        && state.source == source
        && state.chunk_size > 0
        && state.done.len() == state.chunks
        && fs::metadata(with_suffix(dest, ".part")).map(|meta| meta.len() == state.size).unwrap_or(false)
        && let Some(index) = state.done.iter().position(|done| !done)
    {
        let start = index as u64 * state.chunk_size;
        return (start, start + chunk_length(index, state.size, state.chunk_size));
    }
    (0, CHUNK_SIZE)
}

/// The first request, tried again like a chunk is: a server that answers 404 or 5xx once is
/// asked again, and one that says it is busy is waited for, `waiting` told the code meanwhile.
async fn open_with_retries(http: &Http, source: &Source, dest: &Path, cancel: &AtomicBool, waiting: &dyn Fn(u16)) -> Result<Head, Error> {
    let mut attempts: u32 = 0;
    let mut busy_since: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match open_once(http, source, dest).await {
            Ok(head) => {
                waiting(0);
                return Ok(head);
            }
            Err(Error::Status(code)) if is_busy(code) => {
                let since = *busy_since.get_or_insert_with(Instant::now);
                log::line(format!("first {}: busy, HTTP {code}, for {:.0} s", source.shown(), since.elapsed().as_secs_f64()));
                if since.elapsed() > BUSY_PATIENCE {
                    return Err(Error::Status(code));
                }
                if since.elapsed() >= busy_shown_after() {
                    waiting(code);
                }
                wait(busy_pause(), cancel).await?;
            }
            Err(err) => {
                attempts += 1;
                log::line(format!("first {}: {err}; try {attempts} of {ATTEMPTS}", source.shown()));
                if attempts >= ATTEMPTS {
                    return Err(err);
                }
                wait(backoff(attempts), cancel).await?;
            }
        }
    }
}

/// The whole size out of a Content-Range, "bytes 0-1/12345" or "bytes */12345"; none for "/*".
fn content_range_total(response: &Response<Incoming>) -> Option<u64> {
    let header = response.headers().get("content-range")?.to_str().ok()?;
    header.trim().rsplit('/').next()?.trim().parse().ok()
}

/// What a 206 answer says it carries: "bytes first-last/total", or "/*" for a total not known.
struct ContentRange {
    last: u64,
    total: Option<u64>,
}

/// The Content-Range of a 206 answer to a request for the bytes from `from`, read strictly: it
/// must be there and well formed, start at `from`, end within the total, and the body must be as
/// long as it says (Content-Length). A cache, a proxy or a server that answers with another
/// stretch of the file would otherwise have its bytes written as the asked-for ones, and the
/// chunk marked done.
fn range_of(response: &Response<Incoming>, from: u64) -> Result<ContentRange, Error> {
    let Some(header) = response.headers().get("content-range").and_then(|value| value.to_str().ok()).map(str::trim) else {
        return Err(Error::Protocol("the server answered 206 without a Content-Range".into()));
    };
    let bad = || Error::Protocol(format!("the server's Content-Range cannot be read: {header}"));
    let (unit, rest) = header.split_once(' ').ok_or_else(bad)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(bad());
    }
    let (range, total) = rest.split_once('/').ok_or_else(bad)?;
    let total = match total.trim() {
        "*" => None,
        digits => Some(digits.parse::<u64>().map_err(|_| bad())?),
    };
    let (first, last) = range.trim().split_once('-').ok_or_else(bad)?;
    let (first, last) = (first.trim().parse::<u64>().map_err(|_| bad())?, last.trim().parse::<u64>().map_err(|_| bad())?);
    if first > last || total.is_some_and(|total| last >= total) {
        return Err(bad());
    }
    if first != from {
        return Err(Error::Protocol(format!("the server answered with the bytes from {first} where those from {from} were asked for")));
    }
    if let Some(length) = content_length(response)
        && length != last - first + 1
    {
        return Err(Error::Protocol(format!("the server's Content-Length ({length}) does not match its Content-Range ({header})")));
    }
    Ok(ContentRange { last, total })
}

/// The server's Last-Modified for the file, as it wrote it; "" when it gave none.
fn last_modified(response: &Response<Incoming>) -> String {
    response.headers().get("last-modified").and_then(|value| value.to_str().ok()).map(|value| value.trim().to_string()).unwrap_or_default()
}

fn content_length(response: &Response<Incoming>) -> Option<u64> {
    response.headers().get("content-length").and_then(|value| value.to_str().ok()).and_then(|value| value.trim().parse().ok())
}

/// Read what is left of `body` and throw it away, up to `most` bytes: a body read to its end
/// leaves its connection in the pool.
async fn drain(body: &mut Incoming, most: usize) {
    let mut left = most;
    while left > 0 {
        match tokio::time::timeout(Duration::from_secs(5), body.frame()).await {
            Ok(Some(Ok(frame))) => left = left.saturating_sub(frame.data_ref().map_or(0, Bytes::len)),
            _ => return,
        }
    }
}

/// Fetch the file at `source` into `dest`, which is under the download folder `root` (`Folder`),
/// over up to `streams.count` streams, reporting how far it is to `progress` as it goes. A `dest`
/// that is taken gets " (2)" and so on; the path the file got is returned. `cancel` stops it and
/// leaves the `.part` files for a later try. Blocks: call it on a thread of the file's own.
pub fn download(http: &Http, source: &Source, root: &Path, dest: &Path, streams: &Streams, cancel: &AtomicBool, progress: &(dyn Fn(Progress) + Sync)) -> Result<PathBuf, Error> {
    make_folder(root, dest)?;
    let part = with_suffix(dest, ".part");
    let state_path = with_suffix(dest, ".part.json");
    let started = Instant::now();
    // The first request is one of the transfer's streams too: a folder's files together never
    // have more requests out than the budget.
    let permit = http.block_on(streams.budget.clone().acquire_owned()).map_err(|_| Error::Cancelled)?;
    let head = http.block_on(open_with_retries(http, source, dest, cancel, &|code| progress(Progress { done: 0, total: 0, protocol: Protocol::Unknown, waiting: code })))?;
    let protocol = head.probe.protocol;
    let modified = last_modified(&head.response);
    if let Some(total) = head.probe.size {
        let already = if head.probe.ranges { kept(dest, &source.url) } else { 0 };
        check_space(dest, total.saturating_sub(already))?;
    }
    let report = |done, total, waiting| progress(Progress { done, total, protocol, waiting });
    match head.probe {
        Probe { size: Some(total), ranges: true, .. } if total > 0 => {
            http.block_on(multi(http, source, root, &modified, &part, &state_path, total, streams, cancel, &report, head, permit))?;
        }
        Probe { size: Some(0), .. } => {
            drop(permit);
            open_own(root, &part, true)?;
            report(0, 0, 0);
        }
        Probe { size, .. } => {
            let outcome = http.block_on(single(root, &part, size, cancel, &report, head.response));
            drop(permit);
            outcome?;
        }
    }
    let target = finish(root, dest)?;
    log::line(format!("done {}: {} in {:.1} s", source.shown(), size_words(fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0)), started.elapsed().as_secs_f64()));
    Ok(target)
}

/// "12.3 MB", for the log.
fn size_words(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// The chunk a file is cut into: 8 MB whatever its size, as vget has it (a larger chunk for a
/// large file was tried, and the fewer requests were not worth the longer tail).
fn chunk_size(_total: u64) -> u64 {
    CHUNK_SIZE
}

/// Bytes of `dest` that are there from an earlier try from the same address: the done chunks of
/// its `.part` file. (Whether the file changed on the server meanwhile shows at the first answer.)
pub fn kept(dest: &Path, source: &str) -> u64 {
    let Some(state) = read_state(&with_suffix(dest, ".part.json")) else { return 0 };
    if state.source != source || state.chunk_size == 0 || state.done.len() != state.chunks {
        return 0;
    }
    state.done.iter().enumerate().filter(|(_, done)| **done).map(|(index, _)| chunk_length(index, state.size, state.chunk_size)).sum()
}

/// Several streams: the file in chunks, each worker taking the next until none is left and then
/// the tail of another's, the writer thread putting the bytes where they belong. The first
/// answer's body (`head`) is the first chunk, or the start of it, streamed in by a worker of its
/// own while the others fetch the rest.
#[allow(clippy::too_many_arguments)]
async fn multi(
    http: &Http,
    source: &Source,
    root: &Path,
    modified: &str,
    part: &Path,
    state_path: &Path,
    total: u64,
    streams: &Streams,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64, u16),
    head: Head,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<(), Error> {
    let chunk = chunk_size(total);
    let chunks = usize::try_from(total.div_ceil(chunk)).unwrap_or(usize::MAX);
    let file = open_own(root, part, false)?;
    // An earlier try of the same file, from the same address and unchanged on the server, goes
    // on; anything else starts afresh.
    let earlier = read_state(state_path)
        .filter(|state| state.is_of(&source.url, modified))
        .filter(|state| state.size == total && state.chunk_size == chunk && state.chunks == chunks && state.done.len() == chunks)
        .filter(|_| file.metadata().map(|meta| meta.len() == total).unwrap_or(false));
    let done = match earlier {
        Some(state) => state.done,
        None => {
            file.set_len(total).map_err(disk)?;
            vec![false; chunks]
        }
    };
    let already: u64 = done.iter().enumerate().filter(|(_, done)| **done).map(|(index, _)| chunk_length(index, total, chunk)).sum();
    let mut pending: VecDeque<Part> = (0..chunks)
        .filter(|index| !done[*index])
        .map(|index| {
            let start = index as u64 * chunk;
            Part::new(index, start, start + chunk_length(index, total, chunk))
        })
        .collect();
    let mut parts_left: HashMap<usize, usize> = pending.iter().map(|part| (part.chunk, 1)).collect();
    // The head's bytes, when they are the start of a pending chunk: that chunk's first part,
    // and what is left of the chunk goes first in the queue.
    let mut first: Option<Part> = None;
    if head.to > head.from
        && let Some(at) = pending.iter().position(|part| part.offset.load(Ordering::Relaxed) == head.from)
    {
        let whole = pending.remove(at).expect("the part at `at`");
        let stop = whole.stop.load(Ordering::Relaxed);
        let to = head.to.min(stop);
        if to < stop {
            pending.push_front(Part::new(whole.chunk, to, stop));
            parts_left.insert(whole.chunk, 2);
        }
        first = Some(Part::new(whole.chunk, head.from, to));
    }
    let shared = Arc::new(Shared {
        budget: streams.budget.clone(),
        total,
        pending: Mutex::new(pending),
        bytes: AtomicU64::new(already),
        abort: AtomicBool::new(false),
        failed: Mutex::new(None),
        parts: Mutex::new(Vec::new()),
        parts_left: Mutex::new(parts_left),
        busy: Mutex::new(Busy::default()),
        held: AtomicBool::new(false),
        refusals: AtomicU32::new(0),
    });
    progress(already, total, 0);
    let (sender, receiver) = mpsc::channel::<Write>(WRITES_IN_FLIGHT);
    let named = Named { source: source.url.clone(), modified: modified.to_string() };
    let writer = Writer::start(file, root.to_path_buf(), state_path.to_path_buf(), named, total, chunk, done, receiver, shared.clone());
    let workers = streams.count.min(chunks.max(1));
    log::line(format!("start {}: {}, {} chunks of {}, {} streams, {} kept", source.shown(), size_words(total), chunks, size_words(chunk), workers, size_words(already)));
    let source = Arc::new(source.clone());
    let mut set = tokio::task::JoinSet::new();
    let mut spawned = 0;
    if let Some(first) = first {
        shared.parts.lock().unwrap().push(first.clone());
        set.spawn_on(head_worker(http.clone(), source.clone(), shared.clone(), sender.clone(), first, head.response, head.location, permit), http.handle());
        spawned += 1;
    } else {
        drop(permit);
    }
    for _ in spawned..workers {
        set.spawn_on(worker(http.clone(), source.clone(), shared.clone(), sender.clone(), None), http.handle());
    }
    drop(sender);
    // Progress every tick, and the user's cancel passed on, until the last worker is done.
    let mut ticker = tokio::time::interval(PROGRESS_TICK);
    let mut last = (already, 0u16);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if cancel.load(Ordering::Relaxed) {
                    shared.abort.store(true, Ordering::Relaxed);
                }
                let now = (shared.bytes.load(Ordering::Relaxed), shared.busy_code());
                if now != last {
                    last = now;
                    progress(now.0, total, now.1);
                }
            }
            next = set.join_next() => match next {
                None => break,
                Some(Ok(())) => {}
                Some(Err(err)) => shared.fail(Error::Connection(format!("a stream's task failed: {err}"))),
            },
        }
    }
    let written = writer.finish();
    progress(shared.bytes.load(Ordering::Relaxed), total, 0);
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if let Some(err) = shared.failed.lock().unwrap().take() {
        return Err(err);
    }
    written
}

/// The thread with the file: it writes what the streams hand it, in order, and marks a chunk
/// done (in `.part.json`) once its last byte is on disk.
struct Writer {
    thread: std::thread::JoinHandle<Result<(), Error>>,
}

/// Whose `.part` it is: the address and the server's Last-Modified, written into `.part.json`.
struct Named {
    source: String,
    modified: String,
}

impl Writer {
    #[allow(clippy::too_many_arguments)]
    fn start(file: File, root: PathBuf, state_path: PathBuf, named: Named, total: u64, chunk_size: u64, mut done: Vec<bool>, mut receiver: mpsc::Receiver<Write>, shared: Arc<Shared>) -> Writer {
        let thread = std::thread::Builder::new()
            .name("writer".into())
            .spawn(move || {
                while let Some(write) = receiver.blocking_recv() {
                    match write {
                        Write::Data { offset, data } => {
                            if let Err(err) = file.write_all_at(&data, offset) {
                                let err = disk(err);
                                shared.fail(err.clone());
                                // The streams' sends fail from here on, and they stop.
                                return Err(err);
                            }
                        }
                        Write::Done { index, ack } => {
                            done[index] = true;
                            write_state(&root, &state_path, &named, total, chunk_size, &done);
                            let _ = ack.send(());
                        }
                    }
                }
                Ok(())
            })
            .expect("the writer thread");
        Writer { thread }
    }

    /// Wait for the last byte to be written: the streams are done, so the channel closes.
    fn finish(self) -> Result<(), Error> {
        self.thread.join().unwrap_or_else(|_| Err(Error::Disk("the writer stopped".into())))
    }
}

/// One worker: the next chunk, then the tail of another stream's, until there is nothing left,
/// the file failed, or the user stopped it. `location` is where the server sent this stream when
/// it asked last, if it did: the stream asks there for one chunk after another (`fetch_range`).
async fn worker(http: Http, source: Arc<Source>, shared: Arc<Shared>, writer: mpsc::Sender<Write>, mut location: Option<Location>) {
    loop {
        if shared.abort.load(Ordering::Relaxed) {
            return;
        }
        // A stream of the transfer's budget, shared with the other files of a folder.
        let Ok(permit) = shared.budget.clone().acquire_owned().await else { return };
        let Some(part) = next_part(&shared) else { return };
        let outcome = fetch_part(&http, &source, &shared, &writer, &part, &mut location).await;
        drop(permit);
        shared.parts.lock().unwrap().retain(|other| !other.same(&part));
        match outcome {
            Ok(()) => {}
            Err(Error::Cancelled) => return,
            Err(err) => {
                shared.fail(err);
                return;
            }
        }
    }
}

/// The worker with the first answer: it streams that body in, under the permit the first
/// request already holds, then goes on like any other.
#[allow(clippy::too_many_arguments)]
async fn head_worker(
    http: Http,
    source: Arc<Source>,
    shared: Arc<Shared>,
    writer: mpsc::Sender<Write>,
    part: Part,
    mut response: Response<Incoming>,
    mut location: Option<Location>,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let from = part.offset.load(Ordering::Relaxed);
    let end = part.stop.load(Ordering::Relaxed) - 1;
    let served = Served { by: location.as_ref().map(|location| location.host().to_string()).unwrap_or_else(|| source.host()), directly: false };
    let streamed = stream_body(response.body_mut(), &part, &shared, &writer, from, end, Instant::now(), Duration::ZERO, &served).await;
    drop(response);
    // Done, or not: `fetch_part` finishes the part, from where the head's body stopped if it did
    // (and by way of the server then: an address whose body broke off is not asked again).
    let outcome = match streamed {
        Err(err @ Error::Disk(_)) => Err(err),
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Ok(()) => fetch_part(&http, &source, &shared, &writer, &part, &mut location).await,
        Err(_) => {
            location = None;
            fetch_part(&http, &source, &shared, &writer, &part, &mut location).await
        }
    };
    drop(permit);
    shared.parts.lock().unwrap().retain(|other| !other.same(&part));
    match outcome {
        Ok(()) => worker(http, source, shared, writer, location).await,
        Err(Error::Cancelled) => {}
        Err(err) => shared.fail(err),
    }
}

/// The next part in the queue, if any. (An idle stream taking over the tail of a slow one was
/// tried: a request more each time, which PikPak answered with 503s; vget's streams each take
/// whole chunks and nothing else, and so do these.)
fn next_part(shared: &Shared) -> Option<Part> {
    let part = shared.pending.lock().unwrap().pop_front()?;
    shared.parts.lock().unwrap().push(part.clone());
    Some(part)
}

/// `part`, tried again from the last byte handed over when the stream fails; the chunk is marked
/// done once its last part is.
async fn fetch_part(http: &Http, source: &Source, shared: &Shared, writer: &mpsc::Sender<Write>, part: &Part, location: &mut Option<Location>) -> Result<(), Error> {
    let mut attempts: u32 = 0;
    loop {
        if shared.abort.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let from = part.offset.load(Ordering::Relaxed);
        if from >= part.stop.load(Ordering::Relaxed) {
            break;
        }
        match fetch_range(http, source, part, shared, writer, location).await {
            Ok(()) => break,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            // Busy: every stream that asks the server holds back a moment, and this one asks
            // again, as often as the file is worth waiting for.
            Err(Error::Status(code)) if is_busy(code) => {
                log::line(format!("chunk {} of {}: busy, HTTP {code}", part.chunk, source.shown()));
                shared.note_busy(code)?;
            }
            // The disk is the one thing trying again will not help. Everything else may pass next
            // time, as vget has it: a connection that drops, a 429 or a 5xx from a busy server, a
            // 404 from a CDN node that does not have the file yet (PikPak does that), a 200 where a
            // 206 was due.
            Err(err @ Error::Disk(_)) => return Err(err),
            Err(err) => {
                attempts = if part.offset.load(Ordering::Relaxed) > from { 1 } else { attempts + 1 };
                log::line(format!("chunk {} of {}: {err}; try {attempts} of {ATTEMPTS}", part.chunk, source.shown()));
                if attempts >= ATTEMPTS {
                    return Err(err);
                }
                wait(backoff(attempts), &shared.abort).await?;
            }
        }
    }
    // The chunk is done once the last byte of its last part is on disk, not when handed over.
    let last = {
        let mut left = shared.parts_left.lock().unwrap();
        let count = left.entry(part.chunk).or_insert(1);
        *count -= 1;
        let last = *count == 0;
        if last {
            left.remove(&part.chunk);
        }
        last
    };
    if last {
        let (ack, written_down) = oneshot::channel();
        writer.send(Write::Done { index: part.chunk, ack }).await.map_err(|_| Error::Cancelled)?;
        written_down.await.map_err(|_| Error::Cancelled)?;
    }
    Ok(())
}

/// A request for the bytes of `part` from its offset to its stop, and its body streamed in.
///
/// A server may answer a request for a file with a redirect to where the file is: PikPak sends
/// every one to a node of its CDN, with a signed link, and to another node each time. The stream
/// keeps that address (`location`) and asks there for its next part, without going by the server
/// again: one round trip less for every chunk, and, what counts for more, on the connection it
/// already has. Across an ocean a connection takes two seconds to get up to speed, and one left
/// idle while its stream is sent to other nodes starts over, so that a chunk of 8 MB asked of
/// another node each time is over before its connection is up to speed. Measured against PikPak
/// on 2026-11-28 (docs/downloads.md), in turns, over the same twelve streams: 48 MB/s by way of
/// the server for every chunk, 62 at the addresses kept, with a tenth of the requests to the
/// server.
///
/// A node that says it is busy is asked once more, at once: PikPak's nodes say so to one request
/// in thirty, and to half the links they see for the first time when several come together, and
/// take the same request a moment later. An address that still does not answer with the bytes
/// asked for, whatever the reason (the link ran out, the node is busy or gone), is given up,
/// and the stream asks the server as it did for its first chunk; that is not a try that failed.
/// Only the streams that ask the server hold back while it is busy: the others have their
/// addresses, and their bytes are coming.
async fn fetch_range(http: &Http, source: &Source, part: &Part, shared: &Shared, writer: &mpsc::Sender<Write>, location: &mut Option<Location>) -> Result<(), Error> {
    let from = part.offset.load(Ordering::Relaxed);
    let end = part.stop.load(Ordering::Relaxed) - 1;
    let range = format!("bytes={from}-{end}");
    let (mut response, served, started) = 'answer: {
        if let Some(known) = location.take().filter(|_| shared.addresses_hold()) {
            let started = Instant::now();
            let mut asked = ask_there(http, source, &known, &range, from, shared.total).await;
            if let Err(Error::Status(code)) = &asked
                && is_busy(*code)
            {
                log::line(format!("chunk {} at {}: busy, HTTP {code}; asking it once more", part.chunk, known.host()));
                asked = ask_there(http, source, &known, &range, from, shared.total).await;
            }
            match asked {
                Ok((response, found)) => {
                    shared.held.store(true, Ordering::Relaxed);
                    shared.note_flowing();
                    let served = Served { by: found.host().to_string(), directly: true };
                    *location = Some(found);
                    break 'answer (response, served, started);
                }
                Err(err) => {
                    shared.refusals.fetch_add(1, Ordering::Relaxed);
                    log::line(format!("chunk {} at {}: {err}; asking the server again", part.chunk, known.host()));
                }
            }
        }
        shared.wait_if_busy().await?;
        let started = Instant::now();
        let (response, found) = match ask(http, source.request(http, Some(&range))?, from, shared.total).await {
            (Ok(response), found) => (response, found),
            // The server sent the request on, and where it sent it says it is busy: that node
            // is asked once more before the server is held to be busy.
            (Err(Error::Status(code)), Some(node)) if is_busy(code) => {
                log::line(format!("chunk {} at {}: busy, HTTP {code}; asking it once more", part.chunk, node.host()));
                let (response, found) = ask_there(http, source, &node, &range, from, shared.total).await?;
                (response, Some(found))
            }
            (Err(err), _) => return Err(err),
        };
        shared.note_fine();
        let served = Served { by: found.as_ref().map(|found| found.host().to_string()).unwrap_or_else(|| source.host()), directly: false };
        *location = found;
        (response, served, started)
    };
    let answered = started.elapsed();
    let streamed = stream_body(response.body_mut(), part, shared, writer, from, end, started, answered, &served).await;
    // An address whose body broke off is not asked again.
    if matches!(streamed, Err(Error::Connection(_))) {
        *location = None;
    }
    streamed
}

/// Send `request`, which asks for the bytes of the file from `from`: the answer, taken when it
/// is those bytes, of the file as its first answer described it (`total`); and where the answer
/// came from, when the request was sent elsewhere, whether it is taken or not.
async fn ask(http: &Http, request: Request<Full<Bytes>>, from: u64, total: u64) -> (Result<Response<Incoming>, Error>, Option<Location>) {
    let (response, location) = match http.send_located(request).await {
        Ok(answer) => answer,
        Err(failure) => return (Err(failure.into()), None),
    };
    let refused = match response.status().as_u16() {
        206 => match range_of(&response, from) {
            Ok(range) if range.total.is_some_and(|size| size != total) => {
                Error::Protocol(format!("the file's size on the server changed: {} bytes where it was {total}", range.total.unwrap_or_default()))
            }
            Ok(_) => return (Ok(response), location),
            Err(err) => err,
        },
        200 => Error::Protocol("the server ignored the range it said it would answer".into()),
        code => status_error(code),
    };
    (Err(refused), location)
}

/// Ask for `range` of the file at `location`, an address the server sent a stream to; with the
/// address the answer came from: that one, or where it sent the request in its turn.
async fn ask_there(http: &Http, source: &Source, location: &Location, range: &str, from: u64, total: u64) -> Result<(Response<Incoming>, Location), Error> {
    let (answer, moved) = ask(http, source.request_at(http, location, range)?, from, total).await;
    Ok((answer?, moved.unwrap_or_else(|| location.clone())))
}

/// Who sent a body, for the log: the host, and whether the stream asked it directly, at the
/// address it had, or was sent there by the server.
struct Served {
    by: String,
    directly: bool,
}

/// The bytes of a body that starts at `from` and runs to `end`, handed to the writer for where
/// they belong, up to the part's stop (less than `end` when a server sends more than the part);
/// the offset moves as they go.
#[allow(clippy::too_many_arguments)]
async fn stream_body(body: &mut Incoming, part: &Part, shared: &Shared, writer: &mpsc::Sender<Write>, from: u64, end: u64, started: Instant, answered: Duration, served: &Served) -> Result<(), Error> {
    let mut offset = from;
    loop {
        let stop = part.stop.load(Ordering::Relaxed);
        let remaining = stop.saturating_sub(offset);
        if remaining == 0 {
            if stop > end {
                // To the body's end, so that the connection (HTTP/1.1) or the stream is finished
                // properly and the connection stays in the pool.
                drain(body, 64).await;
            }
            let seconds = started.elapsed().as_secs_f64();
            log::line(format!(
                "chunk {} from {}{}: answered in {} ms, {} in {seconds:.2} s ({:.1} MB/s)",
                part.chunk,
                served.by,
                if served.directly { ", asked directly" } else { "" },
                answered.as_millis(),
                size_words(offset - from),
                (offset - from) as f64 / (1024.0 * 1024.0) / seconds.max(0.001)
            ));
            return Ok(());
        }
        let frame = match tokio::time::timeout(STALL_TIMEOUT, body.frame()).await {
            Err(_) => return Err(Error::Connection("the stream brought nothing for a minute".into())),
            Ok(None) => return Err(Error::Connection("the connection closed before the end of the range".into())),
            Ok(Some(Err(err))) => return Err(Error::Connection(err.to_string())),
            Ok(Some(Ok(frame))) => frame,
        };
        let Ok(mut data) = frame.into_data() else { continue };
        if data.is_empty() {
            continue;
        }
        // Never past the part's end: a server that sends more is cut short, and so is a part
        // whose rest another stream took.
        if data.len() as u64 > remaining {
            data.truncate(remaining as usize);
        }
        let count = data.len() as u64;
        writer.send(Write::Data { offset, data }).await.map_err(|_| Error::Cancelled)?;
        offset += count;
        part.offset.store(offset, Ordering::Relaxed);
        shared.bytes.fetch_add(count, Ordering::Relaxed);
        if shared.abort.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
    }
}

/// How long to wait before try number `attempts + 1`: half a second, doubling up to eight (the
/// tests, which only count the tries, wait next to nothing).
fn backoff(attempts: u32) -> Duration {
    if cfg!(test) {
        return Duration::from_millis(10);
    }
    let mut pause = FIRST_BACKOFF;
    for _ in 1..attempts {
        pause = (pause * 2).min(LONGEST_BACKOFF);
    }
    pause
}

/// Sleep `pause`, unless the file is stopped meanwhile.
async fn wait(pause: Duration, stop: &AtomicBool) -> Result<(), Error> {
    let until = tokio::time::Instant::now() + pause;
    while tokio::time::Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        tokio::time::sleep(PROGRESS_TICK.min(until - tokio::time::Instant::now())).await;
    }
    Ok(())
}

/// One stream, from the start: the answer of a server that does not do ranges is the whole
/// file, and here it is streamed in. Nothing to go on from when it fails.
async fn single(root: &Path, part: &Path, size: Option<u64>, cancel: &AtomicBool, progress: &dyn Fn(u64, u64, u16), mut response: Response<Incoming>) -> Result<(), Error> {
    if !response.status().is_success() {
        return Err(status_error(response.status().as_u16()));
    }
    let total = content_length(&response).or(size).unwrap_or(0);
    let mut file = open_own(root, part, true)?;
    let body = response.body_mut();
    let mut done: u64 = 0;
    let mut checked: u64 = 0;
    let mut reported = tokio::time::Instant::now();
    progress(0, total, 0);
    loop {
        let frame = match tokio::time::timeout(STALL_TIMEOUT, body.frame()).await {
            Err(_) => return Err(Error::Connection("the stream brought nothing for a minute".into())),
            Ok(None) => break,
            Ok(Some(Err(err))) => return Err(Error::Connection(err.to_string())),
            Ok(Some(Ok(frame))) => frame,
        };
        let Ok(data) = frame.into_data() else { continue };
        file.write_all(&data).map_err(disk)?;
        done += data.len() as u64;
        // A server that never ends its body must not fill the disk.
        if done - checked >= SPACE_CHECK_EVERY {
            check_space(part, 0)?;
            checked = done;
        }
        if reported.elapsed() >= PROGRESS_TICK {
            progress(done, total.max(done), 0);
            reported = tokio::time::Instant::now();
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
    }
    progress(done, total.max(done), 0);
    Ok(())
}

/// How long chunk `index` of a file of `total` bytes is.
fn chunk_length(index: usize, total: u64, chunk_size: u64) -> u64 {
    let start = index as u64 * chunk_size;
    total.saturating_sub(start).min(chunk_size)
}

fn read_state(path: &Path) -> Option<State> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

/// Which chunks of a file are done, from an earlier try's `.part.json` that names the same
/// file (`source` and `modified`), size and chunk; none otherwise. For engines that cut a file
/// as this one does (sftp.rs).
pub(crate) fn resume_state(path: &Path, source: &str, modified: &str, total: u64, chunk_size: u64) -> Option<Vec<bool>> {
    let state = read_state(path)?;
    let chunks = usize::try_from(total.div_ceil(chunk_size)).ok()?;
    (state.is_of(source, modified) && state.size == total && state.chunk_size == chunk_size && state.chunks == chunks && state.done.len() == chunks).then_some(state.done)
}

/// The `.part.json` of a file cut as this engine cuts it, for sftp.rs.
pub(crate) fn write_resume(root: &Path, path: &Path, source: &str, modified: &str, total: u64, chunk_size: u64, done: &[bool]) {
    write_state(root, path, &Named { source: source.to_string(), modified: modified.to_string() }, total, chunk_size, done);
}

/// Whether the `.part.json` at `path` says the `.part` beside it is `source`'s, in the version
/// `modified`, written in one piece from the start (ftp.rs, whose server gives no ranges): then
/// its bytes are gone on from. A `.part` of another file, of another version, or without the
/// `.part.json` that says whose it is, is not.
pub(crate) fn resume_sequential(path: &Path, source: &str, modified: &str) -> bool {
    read_state(path).is_some_and(|state| state.is_of(source, modified) && state.chunk_size == 0)
}

/// The `.part.json` of a file written in one piece from the start (ftp.rs): whose it is, its
/// size when the server said, no chunks.
pub(crate) fn write_sequential(root: &Path, path: &Path, source: &str, modified: &str, total: Option<u64>) {
    write_state(root, path, &Named { source: source.to_string(), modified: modified.to_string() }, total.unwrap_or(0), 0, &[]);
}

/// Bytes of `dest` that are there from an earlier try of the file at `source`, written in one
/// piece (ftp.rs): its `.part`, as far as it goes, when the `.part.json` beside it says it is that
/// file's. (Whether the file changed on the server meanwhile shows when the download starts.)
pub fn kept_sequential(dest: &Path, source: &str) -> u64 {
    let Some(state) = read_state(&with_suffix(dest, ".part.json")) else { return 0 };
    if state.source != source || state.chunk_size != 0 {
        return 0;
    }
    fs::metadata(with_suffix(dest, ".part")).map(|meta| meta.len()).unwrap_or(0)
}

fn write_state(root: &Path, path: &Path, named: &Named, total: u64, chunk_size: u64, done: &[bool]) {
    let state = State { size: total, chunk_size, chunks: done.len(), done: done.to_vec(), source: named.source.clone(), modified: named.modified.clone() };
    match serde_json::to_string(&state) {
        Ok(text) => {
            if let Err(err) = open_own(root, path, true).and_then(|mut file| file.write_all(text.as_bytes()).map_err(disk)) {
                eprintln!("downloads: cannot write {}: {err}", path.display());
            }
        }
        Err(err) => eprintln!("downloads: cannot describe {}: {err}", path.display()),
    }
}

/// Err when the volume `dest` is on does not have `needed` bytes free, and the margin beyond.
pub fn check_space(dest: &Path, needed: u64) -> Result<(), Error> {
    let folder = dest.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(dest);
    let Some(free) = crate::platform::free_space(folder) else { return Ok(()) };
    if free < needed.saturating_add(SPACE_MARGIN) {
        return Err(Error::Disk(format!("not enough room on the disk: {} free, the file needs {}", size_words(free), size_words(needed))));
    }
    Ok(())
}

// ---- the download folder ---------------------------------------------------------------------------

/// A folder under the download folder, reached from the root one name at a time without
/// following a symbolic link (openat with O_NOFOLLOW and O_DIRECTORY), each folder missing on the
/// way made. Everything the engines write, rename or remove goes through one, by name within it:
/// a link put under the download folder, in place of a file (O_NOFOLLOW again, `file`) or of a
/// folder (this), cannot send them elsewhere; and `..` has no place in a path under the root. The
/// root is the folder the user chose, theirs: it is followed wherever it leads. The music cache
/// writes its files the same way, under its own root (`open_own`, `rename_own`, `remove_own`;
/// src/music/fetch.rs).
pub(crate) struct Folder(OwnedFd);

impl Folder {
    /// The folder `path`, which is under `root` (or is it), `make`ing what is missing on the way;
    /// without `make`, a folder that is not there is an error.
    pub(crate) fn under(root: &Path, path: &Path, make: bool) -> Result<Folder, Error> {
        let relative = path.strip_prefix(root).map_err(|_| Error::Disk(format!("{} is not under the folder {}", path.display(), root.display())))?;
        if make {
            fs::create_dir_all(root).map_err(disk)?;
        }
        let mut folder = Folder(OwnedFd::from(File::open(root).map_err(disk)?));
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(Error::Disk(format!("{} is not a plain path under {}", path.display(), root.display())));
            };
            folder = folder.child(name, make)?;
        }
        Ok(folder)
    }

    /// The folder `name` within this one, `make`ing it when it is not there: a folder, never a
    /// link to one.
    fn child(&self, name: &OsStr, make: bool) -> Result<Folder, Error> {
        let c_name = c_string(name)?;
        if make {
            // SAFETY: a valid folder descriptor and a NUL-terminated name.
            let made = unsafe { sys::mkdirat(self.0.as_raw_fd(), c_name.as_ptr(), 0o755) };
            if made != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(disk(err));
                }
            }
        }
        use sys::flags::{O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_RDONLY};
        // SAFETY: as above; the flags take a folder only, and no link.
        let fd = unsafe { sys::openat(self.0.as_raw_fd(), c_name.as_ptr(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(Error::Disk(format!("{} is not a folder, or is a link: {err}", name.to_string_lossy())));
        }
        // SAFETY: a descriptor openat just gave, owned by nothing else.
        Ok(Folder(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// The file `name` within this folder, made when it is not there, `truncate`d or not: a
    /// regular file, never a link, for reading and writing.
    fn file(&self, name: &OsStr, truncate: bool) -> Result<File, Error> {
        use sys::flags::{O_CLOEXEC, O_CREAT, O_NOFOLLOW, O_RDWR, O_TRUNC};
        let c_name = c_string(name)?;
        let flags = O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC | if truncate { O_TRUNC } else { 0 };
        // SAFETY: a valid folder descriptor and a NUL-terminated name; the mode is a new file's.
        let fd = unsafe { sys::openat(self.0.as_raw_fd(), c_name.as_ptr(), flags, 0o644 as std::os::raw::c_uint) };
        if fd < 0 {
            return Err(disk(std::io::Error::last_os_error()));
        }
        // SAFETY: a descriptor openat just gave, owned by nothing else.
        let file = unsafe { File::from_raw_fd(fd) };
        if !file.metadata().map_err(disk)?.file_type().is_file() {
            return Err(Error::Disk(format!("{} is not a regular file", name.to_string_lossy())));
        }
        Ok(file)
    }

    /// Whether there is something called `name` within this folder, a link included.
    fn has(&self, name: &OsStr) -> bool {
        use sys::flags::{O_CLOEXEC, O_NOFOLLOW, O_RDONLY};
        let Ok(c_name) = c_string(name) else { return true };
        // SAFETY: a valid folder descriptor and a NUL-terminated name.
        let fd = unsafe { sys::openat(self.0.as_raw_fd(), c_name.as_ptr(), O_RDONLY | O_NOFOLLOW | O_CLOEXEC) };
        if fd >= 0 {
            // SAFETY: a descriptor openat just gave, closed here.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
            return true;
        }
        // A link is refused (ELOOP), a file that may not be read too (EACCES): both are there.
        std::io::Error::last_os_error().kind() != std::io::ErrorKind::NotFound
    }

    /// `from` renamed `to`, both within this folder.
    fn rename(&self, from: &OsStr, to: &OsStr) -> Result<(), Error> {
        let (from, to) = (c_string(from)?, c_string(to)?);
        // SAFETY: a valid folder descriptor and two NUL-terminated names.
        if unsafe { sys::renameat(self.0.as_raw_fd(), from.as_ptr(), self.0.as_raw_fd(), to.as_ptr()) } != 0 {
            return Err(disk(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    /// The file `name` within this folder removed; nothing happens when there is none.
    fn remove(&self, name: &OsStr) {
        if let Ok(name) = c_string(name) {
            // SAFETY: a valid folder descriptor and a NUL-terminated name; no flags: a file.
            unsafe { sys::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) };
        }
    }
}

fn c_string(name: &OsStr) -> Result<CString, Error> {
    CString::new(name.as_bytes()).map_err(|_| Error::Disk(format!("{} has a NUL in its name", name.to_string_lossy())))
}

/// The folder of `path` under `root`, and the name of `path` within it.
fn place(root: &Path, path: &Path, make: bool) -> Result<(Folder, OsString), Error> {
    let name = path.file_name().ok_or_else(|| Error::Disk(format!("{} has no name", path.display())))?;
    let parent = path.parent().unwrap_or(root);
    Ok((Folder::under(root, parent, make)?, name.to_os_string()))
}

/// The folder `dest` goes into, made as far as it is missing: before a download starts, so that
/// the room on its volume can be asked about.
pub(crate) fn make_folder(root: &Path, dest: &Path) -> Result<(), Error> {
    place(root, dest, true).map(drop)
}

/// Open, or make, one of the transfer's own files (`.part`, `.part.json`) at `path`, under the
/// download folder `root`, `truncate`d or not: through no symbolic link on the way or in its
/// place, and a regular file once open (`Folder`). A link put into the download folder under the
/// file's name, or in place of a folder on the way, would otherwise have the engine write into
/// whatever it points at.
pub(crate) fn open_own(root: &Path, path: &Path, truncate: bool) -> Result<File, Error> {
    let (folder, name) = place(root, path, true)?;
    folder.file(&name, truncate)
}

/// One of a folder's own files under another name in the same folder, `from` to `to`, both under
/// `root`: in place of whatever is called `to`, and through no symbolic link on the way
/// (`Folder`); a link under either name is the thing renamed or replaced, never followed. For a
/// cache that keeps a file under its own name once all of it is there (src/music/fetch.rs).
pub(crate) fn rename_own(root: &Path, from: &Path, to: &Path) -> Result<(), Error> {
    let (folder, name) = place(root, from, false)?;
    let target = to.file_name().filter(|_| to.parent() == from.parent()).ok_or_else(|| Error::Disk(format!("{} is not beside {}", to.display(), from.display())))?;
    folder.rename(&name, target)
}

/// One of a folder's own files gone: by its name within its folder under `root`, through no link
/// on the way; a link under that name is what goes, not what it points at. Nothing happens when
/// it is not there.
pub(crate) fn remove_own(root: &Path, path: &Path) {
    if let Ok((folder, name)) = place(root, path, false) {
        folder.remove(&name);
    }
}

/// A finished `.part` in its place: `dest` itself, or "name (2).ext", "name (3).ext" … when that
/// is taken; its `.part.json` gone. The path the file got.
pub(crate) fn finish(root: &Path, dest: &Path) -> Result<PathBuf, Error> {
    let (folder, name) = place(root, dest, true)?;
    folder.remove(&with_suffix_name(&name, ".part.json"));
    let target = free_name(|candidate| folder.has(candidate), &name);
    folder.rename(&with_suffix_name(&name, ".part"), &target)?;
    Ok(dest.with_file_name(target))
}

/// `name` itself, or "name (2).ext", "name (3).ext" … when `taken` says it is.
fn free_name(taken: impl Fn(&OsStr) -> bool, name: &OsStr) -> OsString {
    if !taken(name) {
        return name.to_os_string();
    }
    let text = name.to_string_lossy();
    let (stem, extension) = match text.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (text.to_string(), String::new()),
    };
    (2..)
        .map(|n| OsString::from(format!("{stem} ({n}){extension}")))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| name.to_os_string())
}

/// The partial files of `dest`, under the download folder `root`, go: its `.part` and
/// `.part.json`; or, when `dest` is a folder (a folder download stopped half way), every one
/// under it, however deep. Through no link on the way (`Folder`), and never into a linked folder.
pub fn remove_partials(root: &Path, dest: &Path) {
    if fs::symlink_metadata(dest).is_ok_and(|meta| meta.is_dir()) {
        if let Ok(folder) = Folder::under(root, dest, false) {
            remove_partials_in(&folder, dest);
        }
        return;
    }
    let Ok((folder, name)) = place(root, dest, false) else { return };
    folder.remove(&with_suffix_name(&name, ".part"));
    folder.remove(&with_suffix_name(&name, ".part.json"));
}

/// Every partial file within `folder` (which is at `path`) and the folders under it; a link is
/// left alone, wherever it points.
fn remove_partials_in(folder: &Folder, path: &Path) {
    let Ok(entries) = fs::read_dir(path) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name();
        if kind.is_dir() {
            if let Ok(child) = folder.child(&name, false) {
                remove_partials_in(&child, &path.join(&name));
            }
        } else if kind.is_file() {
            let text = name.to_string_lossy();
            if text.ends_with(".part") || text.ends_with(".part.json") {
                folder.remove(&name);
            }
        }
    }
}

/// `path` with `suffix` after its name: "film.mkv" → "film.mkv.part".
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A name with `suffix` after it: "film.mkv" → "film.mkv.part".
fn with_suffix_name(name: &OsStr, suffix: &str) -> OsString {
    let mut whole = name.to_os_string();
    whole.push(suffix);
    whole
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::downloads::http;

    /// A server of one file on the loopback: HTTP/1.1 with keep-alive, ranges when told to, a
    /// count of the connections and of the requests with their Range headers, 429 for the next
    /// `failures` chunk requests, 404 for the next `missing` ones, and 503 for the next
    /// `probe_failures` first requests.
    struct FileServer {
        url: String,
        connections: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<String>>>,
        failures: Arc<AtomicUsize>,
        missing: Arc<AtomicUsize>,
        probe_failures: Arc<AtomicUsize>,
        /// The requests that came with an Authorization header.
        with_account: Arc<AtomicUsize>,
    }

    fn serve(content: Vec<u8>, ranges: bool, authorization: Option<&str>) -> FileServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("the port").port();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let failures = Arc::new(AtomicUsize::new(0));
        let missing = Arc::new(AtomicUsize::new(0));
        let probe_failures = Arc::new(AtomicUsize::new(0));
        let with_account = Arc::new(AtomicUsize::new(0));
        let content = Arc::new(content);
        let authorization = authorization.map(str::to_string);
        let counters = Arc::new(Counters { failures: failures.clone(), missing: missing.clone(), probe_failures: probe_failures.clone(), with_account: with_account.clone() });
        let (opened, seen) = (connections.clone(), requests.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                opened.fetch_add(1, Ordering::SeqCst);
                let (content, seen, counters, authorization) = (content.clone(), seen.clone(), counters.clone(), authorization.clone());
                std::thread::spawn(move || answer(stream, &content, ranges, authorization.as_deref(), &seen, &counters));
            }
        });
        FileServer { url: format!("http://127.0.0.1:{port}/film.mkv"), connections, requests, failures, missing, probe_failures, with_account }
    }

    /// How many of the next requests the server turns away, and how.
    struct Counters {
        failures: Arc<AtomicUsize>,
        missing: Arc<AtomicUsize>,
        probe_failures: Arc<AtomicUsize>,
        with_account: Arc<AtomicUsize>,
    }

    /// Takes one from `counter` when there is one to take.
    fn take(counter: &AtomicUsize) -> bool {
        let mut left = counter.load(Ordering::SeqCst);
        while left > 0 {
            match counter.compare_exchange_weak(left, left - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(now) => left = now,
            }
        }
        false
    }

    fn answer(stream: TcpStream, content: &[u8], ranges: bool, authorization: Option<&str>, requests: &Mutex<Vec<String>>, counters: &Counters) {
        let mut reader = BufReader::new(stream.try_clone().expect("a reader"));
        let mut stream = stream;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let (mut range, mut given) = (None, None);
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "range" => range = Some(value.trim().to_string()),
                        "authorization" => given = Some(value.trim().to_string()),
                        _ => {}
                    }
                }
            }
            requests.lock().unwrap().push(range.clone().unwrap_or_default());
            if given.is_some() {
                counters.with_account.fetch_add(1, Ordering::SeqCst);
            }
            // The first request of a download asks from byte 0 (a two-byte probe, or the first
            // chunk); the rest are "chunks" here.
            let probe = range.as_deref().is_some_and(|range| range.starts_with("bytes=0-"));
            let chunk = !probe && range.is_some();
            let (status, extra, body): (&str, String, &[u8]) = if authorization.is_some() && given.as_deref() != authorization {
                ("401 Unauthorized", String::new(), b"")
            } else if chunk && take(&counters.failures) {
                ("429 Too Many Requests", String::new(), b"")
            } else if chunk && take(&counters.missing) {
                ("404 Not Found", String::new(), b"")
            } else if probe && take(&counters.probe_failures) {
                ("503 Service Unavailable", String::new(), b"")
            } else if let Some((start, end)) = range.as_deref().filter(|_| ranges).and_then(parse_range) {
                if start >= content.len() {
                    ("416 Range Not Satisfiable", format!("Content-Range: bytes */{}\r\n", content.len()), b"")
                } else {
                    let end = end.min(content.len() - 1);
                    ("206 Partial Content", format!("Content-Range: bytes {start}-{end}/{}\r\nAccept-Ranges: bytes\r\n", content.len()), &content[start..=end])
                }
            } else {
                ("200 OK", String::new(), content)
            };
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}\r\n", body.len());
            if stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body)).is_err() {
                return;
            }
        }
    }

    fn parse_range(range: &str) -> Option<(usize, usize)> {
        let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
        Some((start.parse().ok()?, if end.is_empty() { usize::MAX } else { end.parse().ok()? }))
    }

    /// A folder of the test's own under the system's temporary folder, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let folder = std::env::temp_dir().join(format!("finchgram-transfer-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).expect("a scratch folder");
            Scratch(folder)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pattern(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i % 251) as u8 ^ (i / 251 % 7) as u8).collect()
    }

    fn source(server: &FileServer) -> Source {
        Source { url: server.url.clone(), authorization: None }
    }

    fn fetch(server: &FileServer, dest: &Path, connections: usize) -> Result<PathBuf, Error> {
        fetch_from(&server.url, dest, connections)
    }

    fn fetch_from(url: &str, dest: &Path, connections: usize) -> Result<PathBuf, Error> {
        let source = Source { url: url.to_string(), authorization: None };
        download(http::client(), &source, dest.parent().expect("a folder"), dest, &Streams::new(connections), &AtomicBool::new(false), &|_| {})
    }

    #[test]
    fn the_probe_tells_the_size_and_whether_ranges_work() {
        let http = http::client();
        let with = serve(pattern(1000), true, None);
        assert_eq!(probe(http, &source(&with)).unwrap(), Probe { size: Some(1000), ranges: true, protocol: Protocol::Http1 });
        let without = serve(pattern(1000), false, None);
        assert_eq!(probe(http, &source(&without)).unwrap(), Probe { size: Some(1000), ranges: false, protocol: Protocol::Http1 });
        let empty = serve(Vec::new(), true, None);
        assert_eq!(probe(http, &source(&empty)).unwrap(), Probe { size: Some(0), ranges: true, protocol: Protocol::Http1 });
        let with_range = |value: &str| Response::builder().header("content-range", value).body(Full::<Bytes>::default()).unwrap();
        let _ = with_range;
    }

    #[test]
    fn a_file_arrives_in_chunks_over_several_connections() {
        let content = pattern(2 * CHUNK_SIZE as usize + 12345);
        let server = serve(content.clone(), true, None);
        let scratch = Scratch::new("chunks");
        let dest = scratch.path("film.mkv");
        let seen = Mutex::new(Vec::new());
        let got = download(http::client(), &source(&server), &scratch.0, &dest, &Streams::new(4), &AtomicBool::new(false), &|progress| seen.lock().unwrap().push((progress.done, progress.total))).expect("the file");
        assert_eq!(got, dest);
        assert_eq!(fs::read(&dest).unwrap(), content);
        assert!(!with_suffix(&dest, ".part").exists());
        assert!(!with_suffix(&dest, ".part.json").exists());
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.last(), Some(&(content.len() as u64, content.len() as u64)));
        assert!(seen.windows(2).all(|pair| pair[0].0 <= pair[1].0), "progress never goes back: {seen:?}");
        let requests = server.requests.lock().unwrap().clone();
        // The first request is the first chunk itself, not a two-byte probe; then the other two.
        assert_eq!(requests[0], format!("bytes=0-{}", CHUNK_SIZE - 1));
        assert_eq!(requests.len(), 3, "{requests:?}");
        assert!(covers(&requests, content.len()), "every byte asked for: {requests:?}");
    }

    /// Whether `ranges` ("bytes=a-b"), together, ask for every byte of a file of `len` bytes.
    fn covers(ranges: &[String], len: usize) -> bool {
        let mut spans: Vec<(usize, usize)> = ranges.iter().filter_map(|range| parse_range(range)).collect();
        spans.sort();
        let mut reached = 0;
        for (start, end) in spans {
            if start > reached {
                return false;
            }
            reached = reached.max(end + 1);
        }
        reached >= len
    }

    #[test]
    fn connections_are_kept_between_chunks() {
        // Twelve chunks over two workers take a handful of HTTP/1.1 connections, each serving
        // chunk after chunk; without the body read to its end, every chunk would open one of its
        // own, thirteen in all.
        let content = pattern(11 * CHUNK_SIZE as usize + 7);
        let server = serve(content.clone(), true, None);
        let scratch = Scratch::new("keepalive");
        let dest = scratch.path("film.mkv");
        fetch(&server, &dest, 2).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // Twelve requests for twelve chunks, over far fewer connections than that.
        assert_eq!(server.requests.lock().unwrap().len(), 12);
        let connections = server.connections.load(Ordering::SeqCst);
        assert!(connections <= 4, "{connections} connections for 12 chunks over 2");
    }

    #[test]
    fn a_stopped_download_goes_on_where_it_was() {
        let content = pattern(2 * CHUNK_SIZE as usize + 999);
        let server = serve(content.clone(), true, None);
        let scratch = Scratch::new("resume");
        let dest = scratch.path("film.mkv");
        // An earlier try that got the first chunk.
        let part = with_suffix(&dest, ".part");
        let mut earlier = vec![0; content.len()];
        earlier[..CHUNK_SIZE as usize].copy_from_slice(&content[..CHUNK_SIZE as usize]);
        fs::write(&part, &earlier).unwrap();
        let named = Named { source: source(&server).url, modified: String::new() };
        write_state(&scratch.0, &with_suffix(&dest, ".part.json"), &named, content.len() as u64, CHUNK_SIZE, &[true, false, false]);
        assert_eq!(kept(&dest, &named.source), CHUNK_SIZE);
        let got = fetch(&server, &dest, 2).expect("the file");
        assert_eq!(got, dest);
        assert_eq!(fs::read(&dest).unwrap(), content);
        let requests = server.requests.lock().unwrap().clone();
        let lowest = requests.iter().filter_map(|range| parse_range(range)).map(|(start, _)| start).min();
        assert_eq!(lowest, Some(CHUNK_SIZE as usize), "the first chunk is not fetched again: {requests:?}");
        // The first request is the first missing chunk; then the last one.
        assert_eq!(requests.len(), 2);
        assert_eq!(kept(&dest, &named.source), 0);
    }

    #[test]
    fn a_part_of_another_source_or_of_a_changed_file_is_not_gone_on_from() {
        // The same size as the file, but from another address: nothing of it is kept, and the file
        // comes whole from this server.
        let content = pattern(2 * CHUNK_SIZE as usize + 999);
        let server = serve(content.clone(), true, None);
        let scratch = Scratch::new("other-source");
        let dest = scratch.path("film.mkv");
        fs::write(with_suffix(&dest, ".part"), vec![b'A'; content.len()]).unwrap();
        let elsewhere = Named { source: "http://elsewhere.example/film.mkv".into(), modified: String::new() };
        write_state(&scratch.0, &with_suffix(&dest, ".part.json"), &elsewhere, content.len() as u64, CHUNK_SIZE, &[true, false, false]);
        assert_eq!(kept(&dest, &source(&server).url), 0);
        fetch(&server, &dest, 2).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.iter().filter_map(|range| parse_range(range)).map(|(start, _)| start).min(), Some(0), "{requests:?}");
    }

    #[test]
    fn one_stream_when_the_server_does_no_ranges() {
        let content = pattern(100_000);
        let server = serve(content.clone(), false, None);
        let scratch = Scratch::new("single");
        let dest = scratch.path("film.mkv");
        fetch(&server, &dest, 4).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // The first request's answer, a 200 with the whole file, is the download: one request.
        assert_eq!(*server.requests.lock().unwrap(), vec![format!("bytes=0-{}", CHUNK_SIZE - 1)]);
    }

    #[test]
    fn a_busy_server_is_waited_for() {
        // 429 is "busy", waited for as long as it takes, not counted as a try: fifteen of them
        // and the file still comes.
        let content = pattern(CHUNK_SIZE as usize + 100_000);
        let server = serve(content.clone(), true, None);
        server.failures.store(15, Ordering::SeqCst);
        let scratch = Scratch::new("busy");
        let dest = scratch.path("film.mkv");
        fetch(&server, &dest, 1).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // The first chunk, then the second: fifteen tries answered 429, the one that worked.
        assert_eq!(server.requests.lock().unwrap().len(), 17);
    }

    #[test]
    fn a_404_from_a_node_without_the_file_yet_passes() {
        // PikPak's CDN answers 404 for a moment to a range of a file it is still fetching.
        let content = pattern(CHUNK_SIZE as usize + 100_000);
        let server = serve(content.clone(), true, None);
        server.missing.store(1, Ordering::SeqCst);
        let scratch = Scratch::new("missing");
        let dest = scratch.path("film.mkv");
        fetch(&server, &dest, 1).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // The first chunk, the second's 404, the one that worked.
        assert_eq!(server.requests.lock().unwrap().len(), 3);
    }

    #[test]
    fn the_first_request_waits_for_a_busy_server_too() {
        let content = pattern(100_000);
        let server = serve(content.clone(), true, None);
        server.probe_failures.store(12, Ordering::SeqCst);
        let scratch = Scratch::new("probe-retry");
        let dest = scratch.path("film.mkv");
        let waited = Mutex::new(Vec::new());
        download(http::client(), &source(&server), &scratch.0, &dest, &Streams::new(4), &AtomicBool::new(false), &|progress| waited.lock().unwrap().push(progress.waiting)).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // Twelve answers of 503, then the one that worked, which was the whole file; the page
        // was told the 503 meanwhile, and that it was over.
        assert_eq!(server.requests.lock().unwrap().len(), 13);
        let waited = waited.into_inner().unwrap();
        assert!(waited.contains(&503) && waited.last() == Some(&0), "{waited:?}");
    }

    #[test]
    fn a_refused_password_and_a_closed_port_are_told_apart() {
        let server = serve(pattern(10), true, Some("Basic abc"));
        let scratch = Scratch::new("refused");
        assert_eq!(fetch(&server, &scratch.path("film.mkv"), 2), Err(Error::Unauthorized));
        let http = http::client();
        let right = Source { url: server.url.clone(), authorization: Some("Basic abc".into()) };
        assert_eq!(download(http, &right, &scratch.0, &scratch.path("film.mkv"), &Streams::new(2), &AtomicBool::new(false), &|_| {}), Ok(scratch.path("film.mkv")));
        let gone = Source { url: "http://127.0.0.1:1/film.mkv".into(), authorization: None };
        assert!(matches!(download(http, &gone, &scratch.0, &scratch.path("gone.mkv"), &Streams::new(2), &AtomicBool::new(false), &|_| {}), Err(Error::Connection(_))));
    }

    #[test]
    fn cancelled_before_the_first_byte_fetches_nothing() {
        let content = pattern(2 * CHUNK_SIZE as usize);
        let server = serve(content, true, None);
        let scratch = Scratch::new("cancel");
        let dest = scratch.path("film.mkv");
        let cancel = AtomicBool::new(true);
        assert_eq!(download(http::client(), &source(&server), &scratch.0, &dest, &Streams::new(2), &cancel, &|_| {}), Err(Error::Cancelled));
        assert!(!dest.exists());
        assert_eq!(kept(&dest, &source(&server).url), 0);
        assert!(server.requests.lock().unwrap().is_empty());
    }

    /// A server that sends every request on to `target`, as a WebDAV server in front of a CDN
    /// does; it counts its requests, and those that came with an account.
    struct Front {
        url: String,
        requests: Arc<AtomicUsize>,
        with_account: Arc<AtomicUsize>,
    }

    fn redirecting(target: &str) -> Front {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("the port").port();
        let (requests, with_account) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (target, seen, accounts) = (target.to_string(), requests.clone(), with_account.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let (target, seen, accounts) = (target.clone(), seen.clone(), accounts.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().expect("a reader"));
                    let mut stream = stream;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut account = false;
                        loop {
                            let mut header = String::new();
                            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                                return;
                            }
                            if header.trim_end().is_empty() {
                                break;
                            }
                            account |= header.to_ascii_lowercase().starts_with("authorization:");
                        }
                        seen.fetch_add(1, Ordering::SeqCst);
                        if account {
                            accounts.fetch_add(1, Ordering::SeqCst);
                        }
                        if stream.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n").as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Front { url: format!("http://127.0.0.1:{port}/film.mkv"), requests, with_account }
    }

    #[test]
    fn a_stream_keeps_the_address_the_server_sent_it_to() {
        // Six chunks over two streams, from a server that redirects every request to another one:
        // each stream asks the server once, and the other one for its chunks after that, without
        // the account, which was the first server's.
        let content = pattern(5 * CHUNK_SIZE as usize + 7);
        let node = serve(content.clone(), true, None);
        let front = redirecting(&node.url);
        let scratch = Scratch::new("kept-address");
        let dest = scratch.path("film.mkv");
        let source = Source { url: front.url.clone(), authorization: Some("Basic abc".into()) };
        download(http::client(), &source, &scratch.0, &dest, &Streams::new(2), &AtomicBool::new(false), &|_| {}).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        assert_eq!(front.requests.load(Ordering::SeqCst), 2, "one request to the server for each stream");
        assert_eq!(front.with_account.load(Ordering::SeqCst), 2);
        let requests = node.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 6, "{requests:?}");
        assert!(covers(&requests, content.len()), "every byte asked for: {requests:?}");
        assert_eq!(node.with_account.load(Ordering::SeqCst), 0, "the account stays with the server it is for");
    }

    #[test]
    fn an_address_that_stops_answering_is_given_up_for_the_servers_next() {
        // The node answers 404 to the stream's second chunk (a link that ran out): the stream
        // asks the server again, which sends it on, and the file comes; nothing is given up on.
        let content = pattern(2 * CHUNK_SIZE as usize + 100_000);
        let node = serve(content.clone(), true, None);
        node.missing.store(1, Ordering::SeqCst);
        let front = redirecting(&node.url);
        let scratch = Scratch::new("lost-address");
        let dest = scratch.path("film.mkv");
        fetch_from(&front.url, &dest, 1).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), content);
        // The first chunk and the second chunk's new address; the node: three chunks and the 404.
        assert_eq!(front.requests.load(Ordering::SeqCst), 2);
        assert_eq!(node.requests.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_busy_node_is_asked_once_more_before_the_server_is() {
        // 429 from the node, to a stream at its address or to one the server has just sent
        // there: the node is asked again at once, and the server hears nothing of it.
        let content = pattern(3 * CHUNK_SIZE as usize + 100_000);
        for streams in [1, 2] {
            let node = serve(content.clone(), true, None);
            node.failures.store(1, Ordering::SeqCst);
            let front = redirecting(&node.url);
            let scratch = Scratch::new(&format!("busy-node-{streams}"));
            let dest = scratch.path("film.mkv");
            fetch_from(&front.url, &dest, streams).expect("the file");
            assert_eq!(fs::read(&dest).unwrap(), content);
            assert_eq!(front.requests.load(Ordering::SeqCst), streams, "one request to the server for each stream");
            assert_eq!(node.requests.lock().unwrap().len(), 5, "four chunks and the 429");
        }
    }

    #[test]
    fn links_good_for_one_answer_send_every_chunk_by_the_server() {
        // A server that redirects each request to a link of its own that answers once, and 403
        // after that: three streams' worth of such refusals, and the engine stops asking there.
        // The redirect stays within the origin, so the account goes along with every request.
        let content = Arc::new(pattern(9 * CHUNK_SIZE as usize + 5));
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}/film.mkv", listener.local_addr().expect("the port"));
        let (issued, used) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(std::collections::HashSet::new())));
        let (refused, strangers) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (served, links, refusals, unknown) = (content.clone(), issued.clone(), refused.clone(), strangers.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let (served, issued, used, refusals, unknown) = (served.clone(), links.clone(), used.clone(), refusals.clone(), unknown.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().expect("a reader"));
                    let mut stream = stream;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let path = line.split(' ').nth(1).unwrap_or_default().to_string();
                        let (mut range, mut account) = (None, false);
                        loop {
                            let mut header = String::new();
                            if reader.read_line(&mut header).unwrap_or(0) == 0 {
                                return;
                            }
                            let header = header.trim_end().to_ascii_lowercase();
                            if header.is_empty() {
                                break;
                            }
                            if let Some(value) = header.strip_prefix("range:") {
                                range = parse_range(value.trim());
                            }
                            account |= header == "authorization: basic abc";
                        }
                        let (head, body): (String, &[u8]) = if !account {
                            unknown.fetch_add(1, Ordering::SeqCst);
                            ("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".into(), b"")
                        } else if path == "/film.mkv" {
                            let link = issued.fetch_add(1, Ordering::SeqCst);
                            (format!("HTTP/1.1 302 Found\r\nLocation: /once/{link}\r\nContent-Length: 0\r\n\r\n"), b"")
                        } else if !used.lock().unwrap().insert(path) {
                            refusals.fetch_add(1, Ordering::SeqCst);
                            ("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".into(), b"")
                        } else {
                            let (start, end) = range.expect("a range");
                            let end = end.min(served.len() - 1);
                            (format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n", served.len(), end - start + 1), &served[start..=end])
                        };
                        if stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body)).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let scratch = Scratch::new("links-once");
        let dest = scratch.path("film.mkv");
        let source = Source { url, authorization: Some("Basic abc".into()) };
        download(http::client(), &source, &scratch.0, &dest, &Streams::new(1), &AtomicBool::new(false), &|_| {}).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), *content);
        assert_eq!(refused.load(Ordering::SeqCst), ADDRESSES_TRIED as usize, "asked where it was sent a few times, then no more");
        assert_eq!(issued.load(Ordering::SeqCst), 10, "a link for each of the ten chunks");
        assert_eq!(strangers.load(Ordering::SeqCst), 0, "the account goes along within the origin");
    }

    #[test]
    fn twelve_streams_share_one_http2_connection() {
        // A hyper HTTP/2 server on the loopback (cleartext, by prior knowledge), serving ranges
        // of a file: the twelve chunks over four workers all travel over one TCP connection.
        use hyper::service::service_fn;
        use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
        let content = Arc::new(pattern(11 * CHUNK_SIZE as usize + 7));
        let http = Http::build(true);
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.set_nonblocking(true).expect("non-blocking");
        let port = listener.local_addr().expect("the port").port();
        let connections = Arc::new(AtomicUsize::new(0));
        let served = content.clone();
        let opened = connections.clone();
        http.handle().spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("a tokio listener");
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                opened.fetch_add(1, Ordering::SeqCst);
                let served = served.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request: Request<Incoming>| {
                        let served = served.clone();
                        async move { Ok::<_, std::convert::Infallible>(range_of(&served, &request)) }
                    });
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new()).timer(TokioTimer::new()).serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        let source = Source { url: format!("http://127.0.0.1:{port}/film.mkv"), authorization: None };
        let scratch = Scratch::new("h2");
        let dest = scratch.path("film.mkv");
        let seen = Mutex::new(Protocol::Unknown);
        download(&http, &source, &scratch.0, &dest, &Streams::new(4), &AtomicBool::new(false), &|progress| *seen.lock().unwrap() = progress.protocol).expect("the file");
        assert_eq!(fs::read(&dest).unwrap(), *content);
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert_eq!(*seen.lock().unwrap(), Protocol::Http2);
    }

    /// What the HTTP/2 test server answers: the range asked for, or the whole file.
    fn range_of(content: &[u8], request: &Request<Incoming>) -> Response<Full<Bytes>> {
        let range = request.headers().get(RANGE).and_then(|value| value.to_str().ok()).and_then(parse_range);
        match range {
            Some((start, end)) if start < content.len() => {
                let end = end.min(content.len() - 1);
                Response::builder()
                    .status(206)
                    .header("content-range", format!("bytes {start}-{end}/{}", content.len()))
                    .body(Full::new(Bytes::copy_from_slice(&content[start..=end])))
                    .unwrap()
            }
            _ => Response::new(Full::new(Bytes::copy_from_slice(content))),
        }
    }

    /// The real thing, over TLS, against a public CDN that speaks HTTP/2 (Cloudflare): the
    /// platform's trust store, ALPN, a range answered. Needs the network, so only when asked:
    /// cargo test real_https -- --ignored
    #[test]
    #[ignore = "needs the network: cargo test real_https -- --ignored"]
    fn real_https_server_is_reached_over_http2() {
        let http = http::client();
        let source = Source { url: "https://cdnjs.cloudflare.com/ajax/libs/jquery/3.7.1/jquery.min.js".into(), authorization: None };
        let response = http.block_on(http.send(source.request(http, Some("bytes=0-1")).unwrap())).expect("an answer");
        assert_eq!(response.version(), hyper::Version::HTTP_2);
        // Cloudflare answers a range with 206 from its cache and with the whole file otherwise.
        assert!(matches!(response.status().as_u16(), 200 | 206), "{}", response.status());
        let scratch = Scratch::new("real");
        let dest = scratch.path("jquery.min.js");
        download(http, &source, &scratch.0, &dest, &Streams::new(4), &AtomicBool::new(false), &|_| {}).expect("the file");
        let text = fs::read_to_string(&dest).unwrap();
        assert!(text.starts_with("/*! jQuery v3.7.1"), "{}", &text[..40.min(text.len())]);
    }

    /// A real server, named by the environment: FINCHGRAM_BENCH_URL (the WebDAV address),
    /// FINCHGRAM_BENCH_USER, FINCHGRAM_BENCH_PASSWORD, FINCHGRAM_BENCH_FILE (the file's path on
    /// the server, "/Movies/film.mkv") and FINCHGRAM_BENCH_STREAMS (12 unless set). Prints the
    /// speed every two seconds and the engine's log, leaves nothing behind:
    /// cargo test bench_real_server -- --ignored --nocapture
    #[test]
    #[ignore = "needs a server: cargo test bench_real_server -- --ignored --nocapture"]
    fn bench_real_server() {
        use crate::downloads::webdav::Server;
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let (Some(url), Some(file)) = (var("FINCHGRAM_BENCH_URL"), var("FINCHGRAM_BENCH_FILE")) else {
            eprintln!("no server given");
            return;
        };
        let server = Server { url: Server::normalized_url(&url), username: var("FINCHGRAM_BENCH_USER").unwrap_or_default(), password: var("FINCHGRAM_BENCH_PASSWORD").unwrap_or_default() };
        let count: usize = var("FINCHGRAM_BENCH_STREAMS").and_then(|value| value.parse().ok()).unwrap_or(DEFAULT_CONNECTIONS);
        let streams = Streams::new(count);
        let segments: Vec<String> = file.trim_matches('/').split('/').map(str::to_string).collect();
        let (name, folder) = segments.split_last().expect("a file name");
        let source = Source { url: server.file_url(folder, name), authorization: server.authorization() };
        let scratch = Scratch::new("bench");
        let dest = scratch.path(name);
        let started = Instant::now();
        let last = Mutex::new((Instant::now(), 0u64));
        let result = download(http::client(), &source, &scratch.0, &dest, &streams, &AtomicBool::new(false), &|progress| {
            let mut last = last.lock().unwrap();
            if last.0.elapsed() >= Duration::from_secs(2) {
                let rate = progress.done.saturating_sub(last.1) as f64 / 1048576.0 / last.0.elapsed().as_secs_f64();
                eprintln!("{:6.1} s {:8.1} MB {:6.1} MB/s {}", started.elapsed().as_secs_f64(), progress.done as f64 / 1048576.0, rate, progress.protocol.name());
                *last = (Instant::now(), progress.done);
            }
        });
        let seconds = started.elapsed().as_secs_f64();
        let bytes = fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
        eprintln!("result {:?}: {:.1} MB in {seconds:.1} s = {:.1} MB/s on average, {count} streams", result.as_ref().map(|_| ()), bytes as f64 / 1048576.0, bytes as f64 / 1048576.0 / seconds.max(0.001));
        assert!(result.is_ok(), "{result:?}");
    }

    /// A server that answers every request for the file with `status`, `content_range` and `body`,
    /// whatever was asked for, for as long as the test runs.
    fn misanswering_server(status: &'static str, content_range: &'static str, body: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}/file", listener.local_addr().expect("the port"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut head = Vec::new();
                let mut byte = [0u8];
                while !head.ends_with(b"\r\n\r\n") && std::io::Read::read(&mut stream, &mut byte).is_ok_and(|n| n == 1) {
                    head.push(byte[0]);
                }
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Range: {content_range}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body);
            }
        });
        url
    }

    #[test]
    fn an_answer_for_other_bytes_than_asked_is_not_taken() {
        // Asked for the bytes from 0, answered with bytes 2-3 of 4 (and a 4-byte body): a cache or
        // a proxy gone wrong. Nothing of it is written as the file.
        let scratch = Scratch::new("misranged");
        let dest = scratch.path("sample.bin");
        let url = misanswering_server("206 Partial Content", "bytes 2-3/4", b"BBBB");
        let outcome = download(http::client(), &Source { url, authorization: None }, &scratch.0, &dest, &Streams::new(1), &AtomicBool::new(false), &|_| {});
        assert!(matches!(&outcome, Err(Error::Protocol(why)) if why.contains("from 0")), "{outcome:?}");
        assert!(!dest.exists());
        // A Content-Range that cannot be read, and one whose body is not as long as it says.
        let url = misanswering_server("206 Partial Content", "bytes=0-3/4", b"BBBB");
        let outcome = download(http::client(), &Source { url, authorization: None }, &scratch.0, &scratch.path("odd.bin"), &Streams::new(1), &AtomicBool::new(false), &|_| {});
        assert!(matches!(&outcome, Err(Error::Protocol(why)) if why.contains("cannot be read")), "{outcome:?}");
        let url = misanswering_server("206 Partial Content", "bytes 0-1/4", b"BBBB");
        let outcome = download(http::client(), &Source { url, authorization: None }, &scratch.0, &scratch.path("short.bin"), &Streams::new(1), &AtomicBool::new(false), &|_| {});
        assert!(matches!(&outcome, Err(Error::Protocol(why)) if why.contains("Content-Length")), "{outcome:?}");
    }

    #[test]
    fn a_part_file_that_is_a_link_is_not_written_through() {
        let scratch = Scratch::new("linked");
        let victim = scratch.path("victim");
        fs::write(&victim, b"original").expect("the victim");
        let dest = scratch.path("film.mkv");
        std::os::unix::fs::symlink(&victim, with_suffix(&dest, ".part")).expect("a link");
        let server = serve(pattern(100_000), true, None);
        let outcome = fetch(&server, &dest, 2);
        assert!(matches!(&outcome, Err(Error::Disk(why)) if why.contains("symbolic") || why.contains("symlink") || why.contains("not a regular file") || why.contains("Too many levels")), "{outcome:?}");
        assert_eq!(fs::read(&victim).expect("the victim"), b"original");
        assert!(!dest.exists());
    }

    #[test]
    fn a_removed_downloads_partial_files_go_and_nothing_else() {
        let scratch = Scratch::new("partials");
        let dest = scratch.path("film.mkv");
        fs::write(with_suffix(&dest, ".part"), b"half").unwrap();
        fs::write(with_suffix(&dest, ".part.json"), b"{}").unwrap();
        fs::write(scratch.path("notes.txt"), b"kept").unwrap();
        remove_partials(&scratch.0, &dest);
        assert!(!with_suffix(&dest, ".part").exists() && !with_suffix(&dest, ".part.json").exists());
        assert!(scratch.path("notes.txt").exists());
        // A folder: every partial file under it, however deep; the finished ones stay.
        let folder = scratch.path("Season 1");
        fs::create_dir_all(folder.join("Extras")).unwrap();
        fs::write(folder.join("e1.mkv.part"), b"half").unwrap();
        fs::write(folder.join("e1.mkv.part.json"), b"{}").unwrap();
        fs::write(folder.join("e2.mkv"), b"whole").unwrap();
        fs::write(folder.join("Extras").join("x.mkv.part"), b"half").unwrap();
        remove_partials(&scratch.0, &folder);
        assert!(!folder.join("e1.mkv.part").exists() && !folder.join("e1.mkv.part.json").exists() && !folder.join("Extras").join("x.mkv.part").exists());
        assert!(folder.join("e2.mkv").exists());
    }

    #[test]
    fn a_folder_that_is_a_link_is_neither_written_nor_cleaned_through() {
        let scratch = Scratch::new("linked-folder");
        let victim = scratch.path("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("x.mkv.part"), b"theirs").unwrap();
        let root = scratch.path("downloads");
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("server")).unwrap();
        // Writing: the link in the way is refused, before anything is asked of the server.
        let dest = root.join("server").join("film.mkv");
        let outcome = open_own(&root, &with_suffix(&dest, ".part"), true);
        assert!(matches!(&outcome, Err(Error::Disk(why)) if why.contains("link")), "{outcome:?}");
        let server = serve(pattern(10_000), true, None);
        let outcome = download(http::client(), &source(&server), &root, &dest, &Streams::new(1), &AtomicBool::new(false), &|_| {});
        assert!(matches!(&outcome, Err(Error::Disk(_))), "{outcome:?}");
        assert!(!victim.join("film.mkv.part").exists() && !victim.join("film.mkv").exists());
        assert_eq!(server.requests.lock().unwrap().len(), 0);
        // Cleaning: nothing through the link, however it is named.
        remove_partials(&root, &dest.with_file_name("x.mkv"));
        remove_partials(&root, &root.join("server"));
        remove_partials(&root, &root);
        assert_eq!(fs::read(victim.join("x.mkv.part")).unwrap(), b"theirs");
        // A path that climbs out of the root, or is not under it, is refused too.
        assert!(open_own(&root, &root.join("..").join("victim").join("y.part"), true).is_err());
        assert!(open_own(&scratch.path("elsewhere"), &dest, true).is_err());
        assert!(!victim.join("y.part").exists());
        // Real folders on the way are made and used.
        let real = root.join("real").join("deeper").join("film.mkv");
        open_own(&root, &with_suffix(&real, ".part"), true).expect("made on the way");
        assert!(with_suffix(&real, ".part").is_file());
        assert_eq!(finish(&root, &real).expect("finished"), real);
        assert!(real.is_file() && !with_suffix(&real, ".part").exists());
    }

    #[test]
    fn a_taken_name_counts_up() {
        let scratch = Scratch::new("names");
        let folder = Folder::under(&scratch.0, &scratch.0, false).expect("the folder");
        let free = |name: &str| free_name(|candidate| folder.has(candidate), OsStr::new(name));
        assert_eq!(free("film.mkv"), OsString::from("film.mkv"));
        fs::write(scratch.path("film.mkv"), b"").unwrap();
        assert_eq!(free("film.mkv"), OsString::from("film (2).mkv"));
        fs::write(scratch.path("film (2).mkv"), b"").unwrap();
        assert_eq!(free("film.mkv"), OsString::from("film (3).mkv"));
        fs::write(scratch.path("README"), b"").unwrap();
        assert_eq!(free("README"), OsString::from("README (2)"));
        fs::write(scratch.path(".hidden"), b"").unwrap();
        assert_eq!(free(".hidden"), OsString::from(".hidden (2)"));
        // A link counts as taken: the finished file never goes through one.
        std::os::unix::fs::symlink("/nowhere", scratch.path("linked")).unwrap();
        assert_eq!(free("linked"), OsString::from("linked (2)"));
        assert_eq!(with_suffix(Path::new("/a/film.mkv"), ".part"), PathBuf::from("/a/film.mkv.part"));
        // A finished file takes the free name, and the taken one stays as it was.
        fs::write(scratch.path("film.mkv.part"), b"new").unwrap();
        assert_eq!(finish(&scratch.0, &scratch.path("film.mkv")).expect("finished"), scratch.path("film (3).mkv"));
        assert_eq!(fs::read(scratch.path("film (3).mkv")).unwrap(), b"new");
        assert_eq!(fs::read(scratch.path("film.mkv")).unwrap(), b"");
    }

    #[test]
    fn a_file_written_in_one_piece_is_gone_on_from_only_as_its_own() {
        let scratch = Scratch::new("sequential");
        let dest = scratch.path("film.mkv");
        let state = with_suffix(&dest, ".part.json");
        fs::write(with_suffix(&dest, ".part"), b"half of it").unwrap();
        // No `.part.json`: nothing says whose the `.part` is.
        assert!(!resume_sequential(&state, "ftp://host/film.mkv", "100-2026"));
        assert_eq!(kept_sequential(&dest, "ftp://host/film.mkv"), 0);
        write_sequential(&scratch.0, &state, "ftp://host/film.mkv", "100-2026", Some(100));
        assert!(resume_sequential(&state, "ftp://host/film.mkv", "100-2026"));
        assert_eq!(kept_sequential(&dest, "ftp://host/film.mkv"), 10);
        // Another file of the same name, or this one changed on the server: not gone on from.
        assert!(!resume_sequential(&state, "ftp://host/other/film.mkv", "100-2026"));
        assert!(!resume_sequential(&state, "ftp://host/film.mkv", "100-2027"));
        assert_eq!(kept_sequential(&dest, "ftp://host/other/film.mkv"), 0);
        // The chunked engine's state and this one's do not pass for each other.
        assert_eq!(kept(&dest, "ftp://host/film.mkv"), 0);
        write_state(&scratch.0, &state, &Named { source: "ftp://host/film.mkv".into(), modified: "100-2026".into() }, 100, CHUNK_SIZE, &[true]);
        assert!(!resume_sequential(&state, "ftp://host/film.mkv", "100-2026"));
        assert_eq!(kept_sequential(&dest, "ftp://host/film.mkv"), 0);
    }

    #[test]
    fn every_chunk_is_eight_megabytes() {
        assert_eq!(chunk_size(100), CHUNK_SIZE);
        assert_eq!(chunk_size(20 << 30), CHUNK_SIZE);
    }

    #[test]
    fn the_last_chunk_is_shorter() {
        let total = 2 * CHUNK_SIZE + 123;
        assert_eq!(chunk_length(0, total, CHUNK_SIZE), CHUNK_SIZE);
        assert_eq!(chunk_length(1, total, CHUNK_SIZE), CHUNK_SIZE);
        assert_eq!(chunk_length(2, total, CHUNK_SIZE), 123);
        assert_eq!(chunk_length(3, total, CHUNK_SIZE), 0);
    }
}
