//! The IPC: JSON requests that drive a running rsimgv, over a Unix socket, a TCP socket, or HTTP.
//!
//! A request is `{"id": 1, "method": "tabs.list", "params": {}}`, and its answer is either
//! `{"id": 1, "result": {...}}` or `{"id": 1, "error": {"code": "...", "message": "..."}}`.
//!
//! - The Unix socket and the TCP socket take one request per line, and answer with one line per request.
//!   The TCP socket listens on 127.0.0.1 only, unless external access is on, when it listens on all interfaces.
//! - HTTP takes a request as the body of `POST /ipc`, sent with `Content-Type: application/json`, and answers
//!   with the response as the body. A request without that content type is refused: a web page cannot send
//!   it cross-site without a preflight request, which is never answered.
//! - The TCP and HTTP transports require the IPC token (see [`ipc_token`]): on TCP it is the first line of
//!   the connection, `Authorization: Bearer <token>`; on HTTP it is the `Authorization` header. The Unix
//!   socket needs no token: its 0600 mode and a peer-user check keep it to this user.
//!
//! The socket is `rsimgv.sock` in the user's runtime directory unless a path is set, with mode 0600. Methods are in `remote`.
//! Requests are carried out on the GTK thread, where the window is.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gtk::glib;
use serde_json::{json, Value};

/// How long a transport waits for the GTK thread to answer before it gives up. Plugin actions may wait for a
/// network request to a model, so this is generous rather than a UI responsiveness bound.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
/// The largest HTTP body accepted, in bytes.
const MAX_BODY: usize = 1 << 20;
/// The largest line accepted on the line transports and as an HTTP request line, in bytes.
pub(crate) const MAX_LINE: usize = 1 << 20;
/// The most HTTP headers accepted, and the most bytes of headers in one request.
const MAX_HEADERS: usize = 100;
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// How long a connection may idle between reads or block on a write before it is closed.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// The most connections served at once across every transport; further ones are closed at accept.
const MAX_CONNECTIONS: usize = 64;
/// How often an idle listener checks whether it has been told to stop.
const ACCEPT_POLL: Duration = Duration::from_millis(50);

/// A request for the GTK thread to carry out. Its answer goes back to the transport that sent it.
pub struct Call {
    pub method: String,
    pub params: Value,
    reply: mpsc::Sender<Result<Value, Error>>,
    /// Set when the transport stops waiting for the answer. A call still queued when it times out must
    /// never run: its side effects would land long after the caller was told it failed.
    cancelled: Arc<AtomicBool>,
}

impl Call {
    /// A call to 'method' with 'params', and the receiver its answer comes back on.
    pub fn new(method: String, params: Value) -> (Self, mpsc::Receiver<Result<Value, Error>>) {
        let (reply, answer) = mpsc::channel();
        let call = Self { method, params, reply, cancelled: Arc::new(AtomicBool::new(false)) };
        (call, answer)
    }

    pub fn respond(self, answer: Result<Value, Error>) {
        // The transport may have timed out and gone; there is nobody left to tell.
        let _ = self.reply.send(answer);
    }

    /// Whether the transport gave up waiting, so this call should be dropped without running.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// A failed request: a short code a client can match on, and a sentence for people.
#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// Which transports to serve. `socket` is the Unix socket's path, and `None` leaves it off. A TCP or HTTP port of 0
/// leaves that transport off. With `external`, the TCP and HTTP ports listen on all interfaces rather than on localhost.
/// The TCP and HTTP ports also stay off unless `token` names the token a client must present; the Unix socket
/// (`0600`, this user only) needs none.
pub struct Config {
    pub socket: Option<PathBuf>,
    pub tcp_port: u16,
    pub http_port: u16,
    pub external: bool,
    pub token: Option<String>,
}

/// The token the TCP and HTTP transports require, from the environment or a secret file.
///
/// `RSIMGV_IPC_TOKEN` wins when it is set and non-empty. Otherwise the token is the file `ipc-token` in the
/// rsimgv directory of the user's config directory, generated (32 random bytes, hex, mode 0600) the first
/// time it is asked for. `None` only when the file cannot be read or created, in which case the caller
/// leaves the TCP and HTTP transports off.
pub fn ipc_token() -> Option<String> {
    if let Ok(token) = std::env::var("RSIMGV_IPC_TOKEN") {
        if !token.trim().is_empty() {
            return Some(token.trim().to_owned());
        }
    }
    let path = glib::user_config_dir().join("rsimgv").join("ipc-token");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let token = text.trim().to_owned();
        if !token.is_empty() {
            return Some(token);
        }
    }
    let mut bytes = [0u8; 32];
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut random = std::fs::File::open("/dev/urandom").ok()?;
        random.read_exact(&mut bytes).ok()?;
        let token = bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .ok()?;
        file.write_all(token.as_bytes()).ok()?;
        file.write_all(b"\n").ok()?;
        return Some(token);
    }
}

/// Whether `given` is `expected`, compared without short-circuiting on the first differing byte.
pub(crate) fn token_matches(given: &str, expected: &str) -> bool {
    let (given, expected) = (given.as_bytes(), expected.as_bytes());
    let mut diff = (given.len() ^ expected.len()) as u32;
    for index in 0..given.len().max(expected.len()) {
        diff |= u32::from(given.get(index).copied().unwrap_or(0) ^ expected.get(index).copied().unwrap_or(0));
    }
    diff == 0
}

/// Where the Unix socket is when no path is set: `rsimgv.sock` in the user's runtime directory.
pub fn default_socket_path() -> PathBuf {
    glib::user_runtime_dir().join("rsimgv.sock")
}

/// One running transport: the thread accepting its connections, and what to clean up when it stops.
/// For the Unix socket, the cleanup also records the socket file's `(device, inode)`, so stopping removes
/// only the file this listener bound, never a replacement somebody else put at the path.
struct Listener {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    socket: Option<(PathBuf, u64, u64)>,
}

/// The running transports. `apply` stops them all and starts the ones a config enables, so a settings change takes
/// effect at once. Calls from every transport arrive on the channel the server was made with.
pub struct Server {
    calls: mpsc::Sender<Call>,
    listeners: Vec<Listener>,
    connections: Arc<Connections>,
}

impl Server {
    pub fn new(calls: mpsc::Sender<Call>) -> Self {
        Self { calls, listeners: Vec::new(), connections: Arc::new(Connections::new()) }
    }

    /// Stops the running transports, then starts each one `config` enables. A transport that cannot start is
    /// reported, and the others still run.
    pub fn apply(&mut self, config: &Config) {
        self.stop();
        self.connections.stopping.store(false, Ordering::SeqCst);
        if let Some(path) = &config.socket {
            let calls = self.calls.clone();
            match serve_unix(path, calls, self.connections.clone()) {
                Ok(listener) => self.listeners.push(listener),
                Err(err) => eprintln!("rsimgv: could not open the IPC socket {}: {err}", path.display()),
            }
        }
        let host = if config.external { "0.0.0.0" } else { "127.0.0.1" };
        // The TCP and HTTP transports are unauthenticated without a token, so they stay off until one is known.
        let token = config.token.as_deref().filter(|token| !token.is_empty());
        if config.tcp_port != 0 {
            match token {
                None => eprintln!("rsimgv: the IPC TCP port {} stays closed: no IPC token is available", config.tcp_port),
                Some(token) => {
                    let calls = self.calls.clone();
                    let token = token.to_owned();
                    let connections = self.connections.clone();
                    match serve_tcp(host, config.tcp_port, move |stream| {
                        let _ = serve_lines(stream, &calls, Some(&token), &connections);
                    }, self.connections.clone()) {
                        Ok(listener) => self.listeners.push(listener),
                        Err(err) => eprintln!("rsimgv: could not open the IPC TCP port {}: {err}", config.tcp_port),
                    }
                }
            }
        }
        if config.http_port != 0 {
            match token {
                None => eprintln!("rsimgv: the IPC HTTP port {} stays closed: no IPC token is available", config.http_port),
                Some(token) => {
                    let calls = self.calls.clone();
                    let token = token.to_owned();
                    match serve_tcp(host, config.http_port, move |stream| {
                        let _ = serve_http_request(stream, &calls, Some(&token));
                    }, self.connections.clone()) {
                        Ok(listener) => self.listeners.push(listener),
                        Err(err) => eprintln!("rsimgv: could not open the IPC HTTP port {}: {err}", config.http_port),
                    }
                }
            }
        }
    }

    /// Stops every running transport and cuts the connections being served: each listener stops accepting,
    /// every live stream is shut down, and the connection threads are joined (briefly — one still waiting
    /// on the GTK thread is left to notice its cancelled call, not waited on for minutes).
    pub fn stop(&mut self) {
        for listener in self.listeners.drain(..) {
            listener.stop.store(true, Ordering::SeqCst);
            let _ = listener.thread.join();
            if let Some((path, dev, ino)) = listener.socket {
                remove_own_socket(&path, dev, ino);
            }
        }
        self.connections.shutdown_all();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A connection stream: the timeouts every served connection gets, and a way to cut it from `Server::stop`.
trait Stream: Read + Write + Send + Sized + 'static {
    fn set_timeouts(&self);
    /// A callable that shuts this (cloned) stream down, callable from the thread that stops the server.
    fn shutdown_handle(&self) -> Arc<dyn Fn() + Send + Sync>;
}

impl Stream for TcpStream {
    fn set_timeouts(&self) {
        let _ = self.set_read_timeout(Some(IO_TIMEOUT));
        let _ = self.set_write_timeout(Some(IO_TIMEOUT));
    }

    fn shutdown_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        match self.try_clone() {
            Ok(stream) => Arc::new(move || {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }),
            Err(_) => Arc::new(|| {}),
        }
    }
}

impl Stream for UnixStream {
    fn set_timeouts(&self) {
        let _ = self.set_read_timeout(Some(IO_TIMEOUT));
        let _ = self.set_write_timeout(Some(IO_TIMEOUT));
    }

    fn shutdown_handle(&self) -> Arc<dyn Fn() + Send + Sync> {
        match self.try_clone() {
            Ok(stream) => Arc::new(move || {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }),
            Err(_) => Arc::new(|| {}),
        }
    }
}

/// One served connection: how to shut its stream, and the thread serving it once spawned.
struct Live {
    shutdown: Arc<dyn Fn() + Send + Sync>,
    thread: Option<JoinHandle<()>>,
}

/// Every connection currently being served, across all transports. `stop` shuts their streams and joins
/// their threads; accepts beyond `MAX_CONNECTIONS` are turned away.
struct Connections {
    live: Mutex<HashMap<u64, Live>>,
    active: AtomicUsize,
    next: AtomicU64,
    stopping: AtomicBool,
}

impl Connections {
    fn new() -> Self {
        Self { live: Mutex::new(HashMap::new()), active: AtomicUsize::new(0), next: AtomicU64::new(1), stopping: AtomicBool::new(false) }
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Claims a connection slot, or declines when `MAX_CONNECTIONS` are already being served.
    fn try_acquire(&self) -> bool {
        if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            self.active.fetch_sub(1, Ordering::SeqCst);
            false
        } else {
            true
        }
    }

    fn register(&self, id: u64, shutdown: Arc<dyn Fn() + Send + Sync>) {
        self.live.lock().unwrap().insert(id, Live { shutdown, thread: None });
    }

    fn set_thread(&self, id: u64, thread: JoinHandle<()>) {
        if let Some(live) = self.live.lock().unwrap().get_mut(&id) {
            live.thread = Some(thread);
        }
        // No entry: the connection already finished and unregistered; dropping the handle detaches a
        // thread that is at its very end.
    }

    fn unregister(&self, id: u64) {
        if self.live.lock().unwrap().remove(&id).is_some() {
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Cuts every live connection and joins its thread, waiting only briefly for each: a thread parked in
    /// `answer` on the GTK thread cannot be woken by shutting its stream, and `stop` often runs there.
    fn shutdown_all(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let drained: Vec<Live> = self.live.lock().unwrap().drain().map(|(_, live)| live).collect();
        for live in &drained {
            (live.shutdown)();
        }
        for live in drained {
            if let Some(thread) = live.thread {
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !thread.is_finished() && std::time::Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                if thread.is_finished() {
                    let _ = thread.join();
                }
                // Otherwise the handle is dropped and the thread detached; its stream is shut, so it ends
                // at its next read or answer.
            }
        }
        self.active.store(0, Ordering::SeqCst);
    }
}

/// Accepts connections until `stop` is set, handing each one to `serve` on its own tracked thread.
fn accept_loop<S: Stream>(
    stop: Arc<AtomicBool>,
    mut accept: impl FnMut() -> io::Result<S> + Send + 'static,
    serve: impl Fn(S) + Clone + Send + 'static,
    connections: Arc<Connections>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match accept() {
                Ok(stream) => {
                    if connections.stopping() || !connections.try_acquire() {
                        continue;
                    }
                    stream.set_timeouts();
                    let serve = serve.clone();
                    let id = connections.next.fetch_add(1, Ordering::SeqCst);
                    connections.register(id, stream.shutdown_handle());
                    let tracked = connections.clone();
                    let thread = thread::spawn(move || {
                        serve(stream);
                        tracked.unregister(id);
                    });
                    connections.set_thread(id, thread);
                }
                // Nothing is waiting (or accept failed); look again after a moment, so a stop is noticed.
                Err(_) => thread::sleep(ACCEPT_POLL),
            }
        }
    })
}

/// Clears `path` for a bind: a stale socket of this user's is removed, and anything else there (a regular
/// file, a directory, a symlink, another user's socket) is refused, never deleted. Deleting whatever sits
/// at a settings-named path would let an IPC or settings write aim the app at a victim file.
fn prepare_socket_path(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
        Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == unsafe { libc::geteuid() } => {
            std::fs::remove_file(path)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} exists and is not a socket of this user; refusing to remove it", path.display()),
        )),
    }
}

/// Removes the socket at `path`, but only while it is still the file with this `(device, inode)` — the one
/// this listener bound. A replacement at the path is left alone.
fn remove_own_socket(path: &Path, dev: u64, ino: u64) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_socket() && metadata.dev() == dev && metadata.ino() == ino {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether the Unix socket's peer belongs to this user, where the platform says (Linux `SO_PEERCRED`).
/// Elsewhere the socket's 0600 mode is the whole check, and this answers yes.
fn peer_is_this_user(stream: &UnixStream) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let shown = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut size,
            )
        };
        shown == 0 && credentials.uid == unsafe { libc::geteuid() }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = stream;
        true
    }
}

fn serve_unix(path: &Path, calls: mpsc::Sender<Call>, connections: Arc<Connections>) -> io::Result<Listener> {
    prepare_socket_path(path)?;
    // Bind under a tight umask so the socket is 0600 from the moment it exists, not only after a chmod.
    // `apply` runs on one thread at a time, so the brief process-wide change is contained.
    let previous_umask = unsafe { libc::umask(0o077) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(previous_umask) };
    let listener = bound?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let identity = std::fs::metadata(path).map(|metadata| {
        use std::os::unix::fs::MetadataExt;
        (path.to_owned(), metadata.dev(), metadata.ino())
    })?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let served = connections.clone();
    let thread = accept_loop(
        stop.clone(),
        move || listener.accept().map(|(stream, _)| stream),
        move |stream: UnixStream| {
            // The socket is 0600 in a user-owned directory; this is the belt to that mode's braces.
            if peer_is_this_user(&stream) {
                let _ = serve_lines(stream, &calls, None, &served);
            }
        },
        connections,
    );
    Ok(Listener { stop, thread, socket: Some(identity) })
}

/// Listens on `port` on `host`, handing each connection to `serve`.
fn serve_tcp(
    host: &str,
    port: u16,
    serve: impl Fn(TcpStream) + Clone + Send + 'static,
    connections: Arc<Connections>,
) -> io::Result<Listener> {
    let listener = TcpListener::bind((host, port))?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread = accept_loop(stop.clone(), move || listener.accept().map(|(stream, _)| stream), serve, connections);
    Ok(Listener { stop, thread, socket: None })
}

/// The `Authorization: Bearer <token>` a client presents, on TCP's first line and as an HTTP header.
pub(crate) fn bearer_token(line: &str) -> Option<&str> {
    line.trim().strip_prefix("Authorization: Bearer ").map(str::trim)
}

/// One capped line read: the line, the end of the stream, or a line past the size limit.
pub(crate) enum LineRead {
    Line(String),
    End,
    TooLong,
}

/// Reads one line of at most `limit` bytes (newline included when present) without ever buffering more
/// than the limit, however long the sender's line is. A final line without a newline still counts.
pub(crate) fn read_line_capped<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<LineRead> {
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if bytes.is_empty() {
                LineRead::End
            } else {
                LineRead::Line(String::from_utf8_lossy(&bytes).into_owned())
            });
        }
        match available.iter().position(|&byte| byte == b'\n') {
            Some(end) => {
                bytes.extend_from_slice(&available[..=end]);
                reader.consume(end + 1);
                if bytes.len() > limit {
                    return Ok(LineRead::TooLong);
                }
                return Ok(LineRead::Line(String::from_utf8_lossy(&bytes).into_owned()));
            }
            None => {
                bytes.extend_from_slice(available);
                let consumed = available.len();
                reader.consume(consumed);
                if bytes.len() > limit {
                    return Ok(LineRead::TooLong);
                }
            }
        }
    }
}

/// Serves one connection of the line protocol: each line is a request, answered with a line. With a token
/// (the TCP transport), the connection's first line must present it before any request is answered. The
/// connection ends when it idles past the read timeout, sends an over-long line, or the server stops.
fn serve_lines<S: Read + Write>(stream: S, calls: &mpsc::Sender<Call>, token: Option<&str>, connections: &Connections) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    if let Some(expected) = token {
        let first = match read_line_capped(&mut reader, MAX_LINE)? {
            LineRead::End => return Ok(()),
            // An over-long first line cannot be the token; it falls through to unauthorized below.
            LineRead::TooLong => String::new(),
            LineRead::Line(first) => first,
        };
        if !bearer_token(&first).is_some_and(|given| token_matches(given, expected)) {
            writeln!(reader.get_mut(), "{}", failure(Value::Null, "unauthorized", "a valid IPC token is required"))?;
            return Ok(());
        }
    }
    loop {
        if connections.stopping() {
            return Ok(());
        }
        let line = match read_line_capped(&mut reader, MAX_LINE)? {
            LineRead::End => return Ok(()),
            LineRead::TooLong => {
                writeln!(reader.get_mut(), "{}", failure(Value::Null, "line_too_long", "the request line is too large"))?;
                return Ok(());
            }
            LineRead::Line(line) => line,
        };
        if line.trim().is_empty() {
            continue;
        }
        let response = answer(&line, calls);
        writeln!(reader.get_mut(), "{response}")?;
    }
}

/// Serves one HTTP request: `POST /ipc` with a JSON body, answered with the JSON response. With a token
/// (this transport always has one), the request must carry it as `Authorization: Bearer <token>`.
fn serve_http_request<S: Read + Write>(stream: S, calls: &mpsc::Sender<Call>, token: Option<&str>) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let request_line = match read_line_capped(&mut reader, MAX_LINE)? {
        LineRead::Line(line) => line,
        // Nothing to answer: the peer is gone, or its request line alone blew the limit.
        _ => return Ok(()),
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut length = 0usize;
    let mut json_content = false;
    let mut presented = String::new();
    let mut headers_too_large = false;
    let mut header_count = 0usize;
    let mut header_bytes = 0usize;
    loop {
        let header = match read_line_capped(&mut reader, MAX_HEADER_BYTES)? {
            LineRead::Line(header) => header,
            LineRead::End => break,
            LineRead::TooLong => {
                headers_too_large = true;
                break;
            }
        };
        if header.trim().is_empty() {
            break;
        }
        header_count += 1;
        header_bytes += header.len();
        if header_count > MAX_HEADERS || header_bytes > MAX_HEADER_BYTES {
            headers_too_large = true;
            break;
        }
        // Header names are case-insensitive, but the token itself is not: match the name loosely and
        // compare the value exactly.
        let lowered_name = header.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
        if lowered_name == "content-length" {
            length = header.split(':').nth(1).and_then(|value| value.trim().parse().ok()).unwrap_or(0);
        } else if lowered_name == "content-type" {
            json_content = header.split(':').nth(1).is_some_and(|value| value.trim().starts_with("application/json"));
        } else if lowered_name == "authorization" {
            presented = header.trim().to_owned();
        }
    }

    let authorized = token.is_none_or(|expected| bearer_token(&presented).is_some_and(|given| token_matches(given, expected)));
    let (status, content_type, body) = if headers_too_large {
        ("431 Request Header Fields Too Large", "text/plain", "the request headers are too large\n".to_owned())
    } else if !authorized {
        ("401 Unauthorized", "text/plain", "a valid IPC token is required\n".to_owned())
    } else if method != "POST" || path != "/ipc" {
        ("404 Not Found", "text/plain", "POST JSON requests to /ipc\n".to_owned())
    } else if !json_content {
        ("415 Unsupported Media Type", "text/plain", "send the request with Content-Type: application/json\n".to_owned())
    } else if length > MAX_BODY {
        ("413 Payload Too Large", "text/plain", "the request is too large\n".to_owned())
    } else {
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        ("200 OK", "application/json", answer(&String::from_utf8_lossy(&body), calls).to_string())
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    reader.get_mut().write_all(response.as_bytes())
}

/// Sends one call to whoever carries calls out on the GTK thread, and waits for its answer. A call no
/// answer reaches within 'timeout' is marked cancelled, so it is dropped rather than run late (see 'Call').
pub fn request(calls: &mpsc::Sender<Call>, method: &str, params: Value, timeout: Duration) -> Result<Value, Error> {
    let (call, answer) = Call::new(method.to_owned(), params);
    let cancelled = call.cancelled.clone();
    if calls.send(call).is_err() {
        return Err(Error::new("not_running", "rsimgv is not running"));
    }
    match answer.recv_timeout(timeout) {
        Ok(answer) => answer,
        Err(_) => {
            cancelled.store(true, Ordering::SeqCst);
            Err(Error::new("timeout", "rsimgv did not answer in time"))
        }
    }
}

/// Carries out one request's JSON text and returns the response to send back.
fn answer(text: &str, calls: &mpsc::Sender<Call>) -> Value {
    let message: Value = match serde_json::from_str(text) {
        Ok(message) => message,
        Err(err) => return failure(Value::Null, "invalid_json", err.to_string()),
    };
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return failure(id, "invalid_request", "a request needs a method");
    };
    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));

    match request(calls, method, params, ANSWER_TIMEOUT) {
        Ok(result) => json!({"id": id, "result": result}),
        Err(error) => failure(id, error.code, error.message),
    }
}

fn failure(id: Value, code: &str, message: impl Into<String>) -> Value {
    json!({"id": id, "error": {"code": code, "message": message.into()}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_match_only_exactly() {
        assert!(token_matches("s3cret-token", "s3cret-token"));
        assert!(!token_matches("s3cret-toke", "s3cret-token"));
        assert!(!token_matches("s3cret-tokenX", "s3cret-token"));
        assert!(!token_matches("S3CRET-TOKEN", "s3cret-token"));
        assert_eq!(bearer_token("Authorization: Bearer abc\n"), Some("abc"));
        assert_eq!(bearer_token("authorization: Bearer abc"), None);
        assert_eq!(bearer_token("Bearer abc"), None);
    }

    #[test]
    fn a_regular_file_at_the_socket_path_is_refused_and_kept() {
        let directory = std::env::temp_dir().join(format!("rsimgv-ipc-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let victim = directory.join("victim");
        std::fs::write(&victim, "precious").unwrap();
        assert!(prepare_socket_path(&victim).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");

        // A stale socket of this user's is cleared for the next bind, and a missing path is fine.
        let stale = directory.join("stale.sock");
        let _ = UnixListener::bind(&stale).unwrap();
        assert!(prepare_socket_path(&stale).is_ok());
        assert!(!stale.exists());
        assert!(prepare_socket_path(&directory.join("absent.sock")).is_ok());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn capped_lines_stop_at_the_limit_without_buffering_past_it() {
        use std::io::Cursor;
        let mut reader = Cursor::new(b"one\ntwo-without-newline".to_vec());
        assert!(matches!(read_line_capped(&mut reader, 16).unwrap(), LineRead::Line(ref line) if line == "one\n"));
        assert!(matches!(read_line_capped(&mut reader, 16).unwrap(), LineRead::Line(ref line) if line == "two-without-newline"));
        assert!(matches!(read_line_capped(&mut reader, 16).unwrap(), LineRead::End));

        let mut reader = Cursor::new(b"x".repeat(100));
        assert!(matches!(read_line_capped(&mut reader, 16).unwrap(), LineRead::TooLong));

        // Exactly at the limit is accepted, one past it is not.
        let mut reader = Cursor::new(b"1234567890123456\n".to_vec());
        assert!(matches!(read_line_capped(&mut reader, 17).unwrap(), LineRead::Line(_)));
        let mut reader = Cursor::new(b"12345678901234567\n".to_vec());
        assert!(matches!(read_line_capped(&mut reader, 17).unwrap(), LineRead::TooLong));
    }

    #[test]
    fn malformed_requests_are_answered_with_an_error() {
        // With the viewer gone, nothing receives the calls, so a request is answered as not running.
        let (calls, receiver) = mpsc::channel();
        drop(receiver);
        assert_eq!(answer("not json", &calls)["error"]["code"], "invalid_json");
        assert_eq!(answer(r#"{"id": 3}"#, &calls)["error"]["code"], "invalid_request");
        assert_eq!(answer(r#"{"id": 4, "method": "tabs.list"}"#, &calls)["error"]["code"], "not_running");
    }
}
