//! A6 §6 — Groq multipart transport + presence probe, loopback only (Tier 3,
//! QA-owned).
//!
//! QA-owned test-only file: it edits no production source, no governance, no
//! dependency manifest, and it NEVER reaches an external host — the only
//! address dialled anywhere below is `127.0.0.1` (an IP literal, so no
//! resolver runs) on an ephemeral port bound by THIS process.
//!
//! WHY some vectors exercise the wire bytes directly: `groq_endpoint` is
//! https-ONLY by policy (H4/D9 — Groq is a public cloud endpoint, never a
//! loopback proxy), and `post_transcription_multipart` therefore rejects a
//! plain `http://127.0.0.1` base BEFORE opening a socket (asserted below).
//! A loopback double cannot present a certificate the system trust store
//! accepts, so the transport's own TLS send is unreachable by construction.
//! The multipart request bytes are consequently verified by sending EXACTLY
//! what the transport builds — `multipart_boundary()` +
//! `wl_domain::wire::build_multipart_body` with the transport's own argument
//! order — over a loopback socket and parsing the received request. The
//! response-side verdicts (non-JSON, over-size) run through the SHARED
//! bounded reader on the chat route, which is the same `read_json_limited`
//! the transcription route calls with its own 4 MiB cap; that cap's value is
//! pinned here separately.
//!
//! NO BLACKHOLE: every double answers at once; [`WATCHDOG`] fails a call that
//! merely waits out its client deadline, and [`REFUSED_WATCHDOG`] bounds the
//! one case that depends on this Windows host's refused-connect timing.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use wl_app::ProviderGatewayPort;
use wl_domain::groq_wire::GROQ_MAX_RESPONSE_BYTES;
use wl_domain::wire::{build_multipart_body, GENERATION_TIMEOUT, MAX_RESPONSE_BYTES};
use wl_domain::Value;
use wl_http::{
    groq_endpoint, multipart_boundary, post_completion, post_transcription_multipart,
    probe_presence, AttemptFailure, HttpGateway, ProviderError,
};

/// Budget for ONE exchange against a double that answers immediately.
const WATCHDOG: Duration = Duration::from_secs(5);

/// Budget for the REFUSED-port probe only: a refused LOOPBACK connect on this
/// Windows host is answered after ~2.05 s, and the probe's own deadline is 2 s
/// — so the honest worst case sits below 5 s either way.
const REFUSED_WATCHDOG: Duration = Duration::from_secs(10);

/// Server-side bound on one `recv` — the double never blocks a client long.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Server-side bound on one `write` (the over-size response writes 16 MiB).
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wait for the peer to hang up after the answer (phase-9 measured
/// pairing: a plain `close()` right after the answer produces a ~9 % RST on
/// this host, which can discard the queued response).
const DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

/// Non-blocking `accept()` poll interval.
const ACCEPT_POLL: Duration = Duration::from_millis(2);

/// Refuse to buffer a pathological request head.
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// Test sentinel key — never a live credential.
const SENTINEL_KEY: &str = "sk-qa-loopback-multipart-3f7";

/// Serializes every loopback exchange in this binary (see phase 9's note on
/// ephemeral-port churn).
static GATE: Mutex<()> = Mutex::new(());

fn gate() -> std::sync::MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Lock helper that survives a poisoned mutex: a panicking assertion inside a
/// call has already failed its test, so the recorded evidence stays readable.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the double answers with (every test here gets an answer).
struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

/// Above this size a plain `close()` is PROVEN to discard still-queued bytes
/// on Windows (a reset tears down data the peer has not drained yet), so the
/// double keeps the socket open until the peer hangs up instead of
/// half-closing it.
const LARGE_RESPONSE_BYTES: usize = 128 * 1024;

/// Bounded wait for the peer to hang up after a LARGE response.
const LARGE_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// One received request, as the double saw it.
#[derive(Clone)]
struct Request {
    head: String,
    body: Vec<u8>,
}

impl Request {
    fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or_default()
    }

    fn header(&self, key: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case(key) {
                Some(value.trim())
            } else {
                None
            }
        })
    }
}

/// A loopback HTTP double bound to `127.0.0.1:0`.
struct LoopbackServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LoopbackServer {
    /// Bind `127.0.0.1:0` and answer every accepted connection with the
    /// given response.
    fn respond(status: &'static str, content_type: &'static str, body: Vec<u8>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .expect("binding 127.0.0.1 on an ephemeral port must not need an external host");
        listener
            .set_nonblocking(true)
            .expect("the loopback listener must accept non-blocking mode");
        let addr = listener
            .local_addr()
            .expect("a bound loopback listener exposes its address");

        let response = Response {
            status,
            content_type,
            body,
        };
        let hits = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_hits = Arc::clone(&hits);
        let worker_requests = Arc::clone(&requests);
        let worker_stop = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        worker_hits.fetch_add(1, Ordering::SeqCst);
                        serve(stream, &response, &worker_requests);
                    }
                    Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            hits,
            requests,
            stop,
            worker: Some(worker),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Read head + `Content-Length` body, record the request, answer, then close
/// so that NOTHING the peer has not drained yet is discarded.
///
/// TWO measured orderings on this Windows host (both empirically, not
/// assumed):
/// * SMALL response → phase-9's `ShutdownThenDrain`: half-close, then a short
///   bounded drain; a plain `close()` right after the answer produced a
///   `WSAECONNRESET` in ~9 % of exchanges.
/// * LARGE response → keep the socket OPEN (no half-close) until the peer
///   hangs up: half-closing and then closing while megabytes are still queued
///   resets the connection and the peer only ever receives the first ~64 KiB
///   (measured: 65 535 of 16 777 217 bytes).
///
/// The request is recorded BEFORE the response is written: the client's
/// `read_to_end` can return on the response EOF while this thread is still
/// draining, so an after-the-fact push would race the caller's assertions.
fn serve(mut stream: TcpStream, response: &Response, log: &Arc<Mutex<Vec<Request>>>) {
    // PLATFORM HONESTY: an accepted Windows socket inherits the listener's
    // non-blocking state, so blocking mode must be restored explicitly.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok();
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();

    let Some((head, body)) = read_request(&mut stream) else {
        return;
    };
    lock(log).push(Request {
        head: head.clone(),
        body,
    });

    let Response {
        status,
        content_type,
        body: response_body,
    } = response;
    let head_line = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response_body.len()
    );
    let answered = stream.write_all(head_line.as_bytes()).is_ok()
        && stream.write_all(response_body).is_ok()
        && stream.flush().is_ok();
    if !answered {
        // A failed write leaves the client without a verdict; tag the ALREADY
        // recorded request so a failing assertion can tell "sent" from
        // "never sent".
        if let Some(last) = lock(log).last_mut() {
            last.head.push_str("<<WRITE-FAILED>>");
        }
    }

    if response_body.len() > LARGE_RESPONSE_BYTES {
        // Keep the socket alive until the peer has drained and hung up.
        let _ = stream.set_read_timeout(Some(LARGE_DRAIN_TIMEOUT));
    } else {
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(DRAIN_TIMEOUT));
    }
    let mut sink = [0_u8; 1024];
    loop {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Read the request head and its `Content-Length` body bytes → `(head,
/// body)`. `None` when the peer closed before a complete head arrived.
fn read_request(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 2048];
    let head_end = loop {
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(_) => return None,
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let expected = head_end + content_length(&head);
    while buffer.len() < expected {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(_) => break,
        }
    }
    buffer.truncate(expected);
    Some((head, buffer[head_end..].to_vec()))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                return value.trim().parse::<usize>().ok();
            }
            None
        })
        .unwrap_or(0)
}

/// Run `call` on a worker thread and FAIL the test if it hangs.
fn call_within<T, F>(label: &str, budget: Duration, call: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(call());
    });
    let value = match receiver.recv_timeout(budget) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("{label} did not return within {budget:?} — it hung toward its client deadline instead of failing fast")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{label} panicked on the worker thread instead of returning a verdict")
        }
    };
    let _ = worker.join();
    value
}

// ============================================================================
// boundary + endpoint rules
// ============================================================================

#[test]
fn multipart_boundary_is_32_lowercase_hex_chars_unique_per_request() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        let boundary = multipart_boundary();
        assert_eq!(boundary.len(), 32, "uuid4().hex WIRE parity: {boundary:?}");
        assert!(
            boundary
                .chars()
                .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)),
            "lowercase hex only: {boundary:?}"
        );
        assert!(
            seen.insert(boundary.clone()),
            "a boundary must never repeat inside one process: {boundary:?}"
        );
    }
}

#[test]
fn groq_endpoint_is_https_only_and_appends_the_transcription_suffix() {
    // Empty → the Groq registry default (Python `_endpoint` fallback).
    assert_eq!(
        groq_endpoint(""),
        Some("https://api.groq.com/openai/v1/audio/transcriptions".to_owned())
    );
    assert_eq!(
        groq_endpoint("   "),
        Some("https://api.groq.com/openai/v1/audio/transcriptions".to_owned())
    );
    // Trailing slashes are stripped before the suffix (no double slash).
    assert_eq!(
        groq_endpoint("https://api.groq.com/openai/v1/"),
        Some("https://api.groq.com/openai/v1/audio/transcriptions".to_owned())
    );
    assert_eq!(
        groq_endpoint("https://api.groq.com/openai/v1///"),
        Some("https://api.groq.com/openai/v1/audio/transcriptions".to_owned())
    );

    // https-only: this is the rule that makes a plain loopback double
    // unreachable by construction (and the reason this suite sends the wire
    // bytes itself — see the module doc).
    for refused in [
        "http://127.0.0.1:9",
        "http://api.groq.com/openai/v1",
        "ftp://api.groq.com/openai/v1",
        "api.groq.com/openai/v1",
        "//api.groq.com/openai/v1",
        // NB: an EMPTY (or blank) base is NOT refused — it falls back to the
        // Groq registry default, which is a valid https base (asserted above).
        // H4: userinfo, query, and fragment are all refused — a credential
        // in the base URL can never be joined into the request line.
        "https://user:pass@api.groq.com/openai/v1",
        "https://api.groq.com/openai/v1?key=sk-live-123",
        "https://api.groq.com/openai/v1#fragment",
        // Empty authority.
        "https://",
    ] {
        assert_eq!(
            groq_endpoint(refused),
            None,
            "base URL {refused:?} must be refused BEFORE any request exists"
        );
    }
}

#[test]
fn post_transcription_multipart_refuses_a_plain_http_loopback_base_before_any_socket() {
    let _gate = gate();
    let server = LoopbackServer::respond(
        "200 OK",
        "application/json",
        b"{\"text\":\"never reached\"}".to_vec(),
    );

    let base = format!("http://127.0.0.1:{}", server.port());
    let outcome = call_within(
        "post_transcription_multipart(http loopback)",
        WATCHDOG,
        move || {
            post_transcription_multipart(
                &base,
                Some(SENTINEL_KEY),
                &[("model", "whisper-1")],
                ("file", "segment.wav", "audio/wav", b"RIFF"),
            )
        },
    );

    assert_eq!(
        outcome,
        Err(AttemptFailure::Definitive(ProviderError::InvalidBaseUrl)),
        "a plain-http base must be rejected as a pre-flight verdict"
    );
    // The double above was never dialled: the rejection happens before the
    // request exists (and no external host was reachable either).
    assert_eq!(
        server.hits(),
        0,
        "InvalidBaseUrl must be decided WITHOUT opening a socket"
    );
}

// ============================================================================
// multipart wire bytes (built exactly as the transport builds them)
// ============================================================================

/// Split `haystack` on every occurrence of `needle`.
fn split_on<'a>(mut haystack: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    loop {
        match find(haystack, needle) {
            Some(index) => {
                parts.push(&haystack[..index]);
                haystack = &haystack[index + needle.len()..];
            }
            None => {
                parts.push(haystack);
                return parts;
            }
        }
    }
}

/// Parsed multipart part: `Content-Disposition` name/filename, optional
/// `Content-Type`, and the raw value.
struct Part {
    name: Option<String>,
    filename: Option<String>,
    content_type: Option<String>,
    value: Vec<u8>,
}

impl Part {
    fn value_text(&self) -> &str {
        std::str::from_utf8(&self.value).expect("text parts are UTF-8 by construction")
    }
}

/// Parse a received multipart body with the boundary from the request's
/// `Content-Type` header.
fn parse_multipart(content_type: &str, body: &[u8]) -> Vec<Part> {
    let boundary = content_type
        .split(';')
        .map(str::trim)
        .find_map(|directive| directive.strip_prefix("boundary="))
        .expect("the Content-Type must carry the boundary");

    let delimiter = format!("--{boundary}\r\n").into_bytes();
    let terminator = format!("--{boundary}--\r\n").into_bytes();
    assert_eq!(
        find(body, &delimiter),
        Some(0),
        "the body must START with the opening delimiter"
    );
    assert_eq!(
        find(body, &terminator),
        Some(body.len() - terminator.len()),
        "the body must END with the closing delimiter"
    );

    let chunks = split_on(body, &delimiter);
    // chunks[0] is the empty prefix before the first delimiter; the trailing
    // `--boundary--\r\n` terminator rides on the tail of the last part.
    chunks
        .iter()
        .skip(1)
        .enumerate()
        .map(|(index, chunk)| {
            let header_end = find(chunk, b"\r\n\r\n")
                .expect("every part separates headers from its value with a blank line");
            let headers = String::from_utf8_lossy(&chunk[..header_end]);
            let mut value = &chunk[header_end + 4..];
            if index + 1 == chunks.len() - 1 {
                // Last part: the tail is `value` + CRLF + the closing
                // delimiter that `split_on` does not treat as a delimiter.
                value = &value[..value.len() - (2 + terminator.len())];
            } else {
                value = &value[..value.len() - 2];
            }
            Part {
                name: quoted(&headers, "name"),
                filename: quoted(&headers, "filename"),
                content_type: header_value(&headers, "Content-Type").map(ToOwned::to_owned),
                value: value.to_vec(),
            }
        })
        .collect()
}

/// `key="value"` from a `Content-Disposition` line.
fn quoted(headers: &str, key: &str) -> Option<String> {
    let line = headers.lines().find(|line| {
        line.trim()
            .to_ascii_lowercase()
            .starts_with("content-disposition")
    })?;
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

/// First `Key: value` header line, case-insensitive.
fn header_value<'a>(headers: &'a str, key: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case(key) {
            Some(value.trim())
        } else {
            None
        }
    })
}

#[test]
fn the_transport_wire_bytes_parse_as_the_v1_multipart_request() {
    let _gate = gate();
    let server =
        LoopbackServer::respond("200 OK", "application/json", b"{\"text\":\"ok\"}".to_vec());

    // EXACTLY what `post_transcription_multipart` assembles: the boundary
    // generator, the shared body builder, the transport's field order, and
    // the fixed `("file", "segment.wav", "audio/wav", wav)` part.
    let boundary = multipart_boundary();
    let wav = b"RIFF-fake-wav-bytes-are-not-needed-for-a-parser-check".to_vec();
    let fields: Vec<(&str, &str)> = vec![
        ("model", "whisper-large-v3-turbo"),
        ("response_format", "verbose_json"),
        ("timestamp_granularities[]", "word"),
        ("language", "ar"),
    ];
    let body = build_multipart_body(
        &boundary,
        &fields,
        ("file", "segment.wav", "audio/wav", &wav),
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let head = format!(
        "POST /audio/transcriptions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        server.port(),
        body.len()
    );

    let mut stream = TcpStream::connect(("127.0.0.1", server.port()))
        .expect("loopback connect must succeed without any resolver");
    stream
        .set_read_timeout(Some(WATCHDOG))
        .expect("the test client sets its own bound");
    stream.write_all(head.as_bytes()).expect("head is sent");
    stream.write_all(&body).expect("body is sent");
    stream.flush().expect("flushed");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);

    assert_eq!(
        server.hits(),
        1,
        "exactly ONE connection reached the double"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request.request_line(),
        "POST /audio/transcriptions HTTP/1.1"
    );
    let received_content_type = request
        .header("Content-Type")
        .expect("the multipart content type must ride the wire");
    assert_eq!(
        received_content_type,
        format!("multipart/form-data; boundary={boundary}")
    );

    let parts = parse_multipart(received_content_type, &request.body);
    assert_eq!(
        parts.len(),
        5,
        "four text parts in wire order, then the file part"
    );

    let names: Vec<Option<&str>> = parts.iter().map(|part| part.name.as_deref()).collect();
    assert_eq!(
        names,
        [
            Some("model"),
            Some("response_format"),
            Some("timestamp_granularities[]"),
            Some("language"),
            Some("file"),
        ],
        "field ORDER is the V1-verified vendor contract"
    );
    assert_eq!(parts[0].value_text(), "whisper-large-v3-turbo");
    assert_eq!(parts[1].value_text(), "verbose_json");
    assert_eq!(parts[2].value_text(), "word");
    assert_eq!(parts[3].value_text(), "ar");

    let file = &parts[4];
    assert_eq!(file.filename.as_deref(), Some("segment.wav"));
    assert_eq!(
        file.content_type.as_deref(),
        Some("audio/wav"),
        "the file part carries its declared MIME type"
    );
    assert_eq!(
        file.value, wav,
        "the audio bytes arrive at the far end byte-for-byte"
    );
}

// ============================================================================
// shared bounded-reader verdicts (the same `read_json_limited` the
// transcription route calls with `GROQ_MAX_RESPONSE_BYTES`)
// ============================================================================

#[test]
fn the_transcription_response_cap_is_4_mib_and_distinct_from_the_chat_cap() {
    assert_eq!(GROQ_MAX_RESPONSE_BYTES, 4 * 1024 * 1024);
    assert_eq!(MAX_RESPONSE_BYTES, 16 * 1024 * 1024);
    assert_ne!(GROQ_MAX_RESPONSE_BYTES, MAX_RESPONSE_BYTES);
    // The transcription route's TOTAL deadline == `whisper_http
    // .TRANSCRIPTION_TIMEOUT` (120 s) — Python parity for the bounded send.
    assert_eq!(GENERATION_TIMEOUT, 120);
}

#[test]
fn a_completed_non_json_body_is_a_definitive_non_json_verdict() {
    let _gate = gate();
    let server = LoopbackServer::respond(
        "200 OK",
        "application/json",
        b"<html>definitely not json</html>".to_vec(),
    );
    let base = server.base_url();
    let payload = Value::Object(Default::default());

    let outcome = call_within("post_completion(non-json)", WATCHDOG, move || {
        post_completion(&base, Some(SENTINEL_KEY), &payload)
    });

    assert_eq!(
        outcome,
        Err(AttemptFailure::Definitive(ProviderError::NonJsonBody)),
        "a completed 200 with an undecodable body is a DEFINITIVE verdict, \
         never a transport failure and never a replay"
    );
    assert_eq!(
        server.hits(),
        1,
        "a completed verdict is never replayed (H6)"
    );
}

#[test]
fn an_over_size_body_is_a_definitive_response_too_large_verdict() {
    let _gate = gate();
    // One byte PAST the chat route's cap: `read_bounded` reads `max + 1` and
    // then refuses, so an unbounded endpoint can never be buffered. The
    // transcription route runs the SAME code with the 4 MiB constant pinned
    // above (its own send cannot be looped back — see the module doc).
    let oversized = vec![b'x'; MAX_RESPONSE_BYTES + 1];
    let server = LoopbackServer::respond("200 OK", "application/json", oversized);
    let base = server.base_url();
    let payload = Value::Object(Default::default());

    let outcome = call_within("post_completion(over-size)", WATCHDOG, move || {
        post_completion(&base, None, &payload)
    });

    assert_eq!(
        outcome,
        Err(AttemptFailure::Definitive(ProviderError::ResponseTooLarge)),
        "an over-size body is refused by the bounded reader, not decoded; hits={} heads={:?}",
        server.hits(),
        server
            .requests()
            .iter()
            .map(|request| request.head.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(server.hits(), 1, "no replay of a completed verdict (H6)");
}

#[test]
fn a_completed_5xx_is_definitive_and_runs_exactly_once() {
    let _gate = gate();
    let server =
        LoopbackServer::respond("500 Internal Server Error", "application/json", Vec::new());
    let base = server.base_url();
    let payload = Value::Object(Default::default());

    let outcome = call_within("post_completion(500)", WATCHDOG, move || {
        post_completion(&base, None, &payload)
    });

    assert_eq!(
        outcome,
        Err(AttemptFailure::Definitive(ProviderError::HttpStatus(500)))
    );
    assert_eq!(
        server.hits(),
        1,
        "the status verdict precedes the body read and is never replayed"
    );
}

// ============================================================================
// presence probe — any HTTP answer is present, only silence is absent
// ============================================================================

#[test]
fn probe_presence_treats_a_404_on_the_bare_base_as_present() {
    let _gate = gate();
    let server = LoopbackServer::respond("404 Not Found", "text/plain", b"not here".to_vec());
    let base = server.base_url();

    let outcome = call_within("probe_presence(404)", WATCHDOG, move || {
        probe_presence(&base, Duration::from_secs(2))
    });

    assert_eq!(
        outcome,
        Ok(()),
        "ANY HTTP answer — a 404 included — proves the server is present \
         (Python `require_ollama`)"
    );
    assert_eq!(server.hits(), 1);

    // Same verdict through the PRODUCTION adapter: `HttpGateway` delegates to
    // the same function, and the trait call must behave identically.
    let gateway = HttpGateway;
    let base = server.base_url();
    assert_eq!(
        gateway.probe_presence(&base, Duration::from_secs(2)),
        Ok(()),
        "the production ProviderGatewayPort adapter must agree"
    );
}

#[test]
fn probe_presence_reports_absent_on_a_refused_loopback_port() {
    let _gate = gate();
    // Bind, read the ephemeral port, DROP the listener: nothing answers.
    let probe = TcpListener::bind(("127.0.0.1", 0)).expect("ephemeral loopback bind must succeed");
    let port = probe
        .local_addr()
        .expect("the probe exposes its address")
        .port();
    drop(probe);

    let base = format!("http://127.0.0.1:{port}");
    let started = Instant::now();
    let outcome = call_within("probe_presence(refused)", REFUSED_WATCHDOG, move || {
        probe_presence(&base, Duration::from_secs(2))
    });
    let elapsed = started.elapsed();

    assert_eq!(
        outcome,
        Err(wl_app::PresenceError),
        "only connect/timeout/DNS failures mean ABSENT (fail-closed: the \
         caller must never fall back to a cloud route)"
    );
    assert!(
        elapsed < REFUSED_WATCHDOG,
        "a refused loopback port took {elapsed:?}, past the refusal budget"
    );
}
