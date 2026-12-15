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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gtk::glib;
use serde_json::{json, Value};

/// How long a transport waits for the GTK thread to answer before it gives up. Plugin actions may wait for a
/// network request to a model, so this is generous rather than a UI responsiveness bound.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);
/// The largest HTTP body accepted, in bytes.
const MAX_BODY: usize = 1 << 20;
/// How often an idle listener checks whether it has been told to stop.
const ACCEPT_POLL: Duration = Duration::from_millis(50);

/// A request for the GTK thread to carry out. Its answer goes back to the transport that sent it.
pub struct Call {
    pub method: String,
    pub params: Value,
    reply: mpsc::Sender<Result<Value, Error>>,
}

impl Call {
    pub fn respond(self, answer: Result<Value, Error>) {
        // The transport may have timed out and gone; there is nobody left to tell.
        let _ = self.reply.send(answer);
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
fn token_matches(given: &str, expected: &str) -> bool {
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
}

impl Server {
    pub fn new(calls: mpsc::Sender<Call>) -> Self {
        Self { calls, listeners: Vec::new() }
    }

    /// Stops the running transports, then starts each one `config` enables. A transport that cannot start is
    /// reported, and the others still run.
    pub fn apply(&mut self, config: &Config) {
        self.stop();
        if let Some(path) = &config.socket {
            let calls = self.calls.clone();
            match serve_unix(path, calls) {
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
                    match serve_tcp(host, config.tcp_port, move |stream| {
                        let _ = serve_lines(stream, &calls, Some(&token));
                    }) {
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
                    }) {
                        Ok(listener) => self.listeners.push(listener),
                        Err(err) => eprintln!("rsimgv: could not open the IPC HTTP port {}: {err}", config.http_port),
                    }
                }
            }
        }
    }

    /// Stops every running transport. Each one has finished accepting when this returns; connections already
    /// being answered finish on their own.
    pub fn stop(&mut self) {
        for listener in self.listeners.drain(..) {
            listener.stop.store(true, Ordering::SeqCst);
            let _ = listener.thread.join();
            if let Some((path, dev, ino)) = listener.socket {
                remove_own_socket(&path, dev, ino);
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Accepts connections until `stop` is set, handing each one to `serve` on its own thread.
fn accept_loop<S: Send + 'static>(
    stop: Arc<AtomicBool>,
    mut accept: impl FnMut() -> io::Result<S> + Send + 'static,
    serve: impl Fn(S) + Clone + Send + 'static,
) -> JoinHandle<()> {
    thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match accept() {
                Ok(stream) => {
                    let serve = serve.clone();
                    thread::spawn(move || serve(stream));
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

fn serve_unix(path: &Path, calls: mpsc::Sender<Call>) -> io::Result<Listener> {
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
    let thread = accept_loop(
        stop.clone(),
        move || listener.accept().map(|(stream, _)| stream),
        move |stream: UnixStream| {
            // The socket is 0600 in a user-owned directory; this is the belt to that mode's braces.
            if peer_is_this_user(&stream) {
                let _ = serve_lines(stream, &calls, None);
            }
        },
    );
    Ok(Listener { stop, thread, socket: Some(identity) })
}

/// Listens on `port` on `host`, handing each connection to `serve`.
fn serve_tcp(host: &str, port: u16, serve: impl Fn(TcpStream) + Clone + Send + 'static) -> io::Result<Listener> {
    let listener = TcpListener::bind((host, port))?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread = accept_loop(stop.clone(), move || listener.accept().map(|(stream, _)| stream), serve);
    Ok(Listener { stop, thread, socket: None })
}

/// The `Authorization: Bearer <token>` a client presents, on TCP's first line and as an HTTP header.
fn bearer_token(line: &str) -> Option<&str> {
    line.trim().strip_prefix("Authorization: Bearer ").map(str::trim)
}

/// Serves one connection of the line protocol: each line is a request, answered with a line. With a token
/// (the TCP transport), the connection's first line must present it before any request is answered.
fn serve_lines<S: Read + Write>(stream: S, calls: &mpsc::Sender<Call>, token: Option<&str>) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    if let Some(expected) = token {
        let mut first = String::new();
        if reader.read_line(&mut first)? == 0 {
            return Ok(());
        }
        if !bearer_token(&first).is_some_and(|given| token_matches(given, expected)) {
            reader.get_mut().write_all(
                failure(Value::Null, "unauthorized", "a valid IPC token is required").to_string().as_bytes(),
            )?;
            reader.get_mut().write_all(b"\n")?;
            return Ok(());
        }
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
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
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut length = 0usize;
    let mut json_content = false;
    let mut presented = String::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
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
    let (status, content_type, body) = if !authorized {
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

    let (reply, answer) = mpsc::channel();
    let call = Call { method: method.to_owned(), params, reply };
    if calls.send(call).is_err() {
        return failure(id, "not_running", "rsimgv is not running");
    }
    match answer.recv_timeout(ANSWER_TIMEOUT) {
        Ok(Ok(result)) => json!({"id": id, "result": result}),
        Ok(Err(error)) => json!({"id": id, "error": {"code": error.code, "message": error.message}}),
        Err(_) => failure(id, "timeout", "rsimgv did not answer in time"),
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
    fn malformed_requests_are_answered_with_an_error() {
        // With the viewer gone, nothing receives the calls, so a request is answered as not running.
        let (calls, receiver) = mpsc::channel();
        drop(receiver);
        assert_eq!(answer("not json", &calls)["error"]["code"], "invalid_json");
        assert_eq!(answer(r#"{"id": 3}"#, &calls)["error"]["code"], "invalid_request");
        assert_eq!(answer(r#"{"id": 4, "method": "tabs.list"}"#, &calls)["error"]["code"], "not_running");
    }
}
