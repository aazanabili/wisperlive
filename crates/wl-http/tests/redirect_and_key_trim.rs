//! Track 1 HN-hardening Phase P2 (HN-RS9-01/02) — redirect pin + Authorization
//! key-trim contract on the LOOPBACK wire (Tier 3 verification,
//! `qa-test-assurance`).
//!
//! WHY this suite: `privacy_and_preflight.rs` proves key decisions BEFORE a
//! socket exists, but the HN-RS9-01 redirect pin (same-origin as the ORIGINAL
//! endpoint, ≤3 hops) and the HN-RS9-02 trim only become observable on a REAL
//! exchange — reqwest consults `redirect::policy()` inside `send()`, and
//! `Authorization` only exists on the wire. This file drives the crate's own
//! public entry points (`fetch_models`, `post_completion`) against a local
//! HTTP double that answers 307/200 and records every request byte-for-byte.
//!
//! HARD BOUND: the ONLY address ever dialled is `127.0.0.1` (an IP literal, so
//! no resolver is involved) on an ephemeral port bound by THIS process. No
//! external host, no DNS, no new crate — std networking plus the crate's own
//! public API only.
//!
//! NO FLAKE: every response is closed with the measured `ShutdownThenDrain`
//! strategy (a plain `close()` after an answer produced ~9% `WSAECONNRESET`
//! on this Windows host — see `loopback_transport.rs`). Every exchange runs
//! under [`WATCHDOG`], so a hung call FAILS instead of stalling CI.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use serde_json::json;
use wl_http::{fetch_models, post_completion};

/// Wall-clock budget for ONE exchange against a server that answers at once.
/// A fifth of the 15 s model deadline: a verdict inside this budget cannot
/// have been produced by waiting out a timeout.
const WATCHDOG: Duration = Duration::from_secs(5);

/// Server-side bound on a single `recv`: the double never blocks a client
/// for longer than this.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Bounded wait for the peer to hang up after our half-close (drain phase).
const DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

/// Non-blocking `accept()` poll interval for the server loop.
const ACCEPT_POLL: Duration = Duration::from_millis(2);

/// Refuse to buffer a pathological request head — the double is a test aid,
/// not a parser under test.
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// The one non-empty key used to prove Authorization behaviour on the wire
/// (D2: a TEST sentinel, never a live credential).
const SENTINEL_KEY: &str = "sk-qa-redirect-sentinel-9f3";

/// Serializes EVERY exchange in this binary: concurrent doubles churn the
/// ephemeral port space, and cross-contaminating hit counts would be
/// indistinguishable from a policy breach (same reasoning as the
/// `loopback_transport.rs` gate).
static GATE: Mutex<()> = Mutex::new(());

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the double does with a connection it has fully read.
enum Reply {
    /// `307` with an absolute `Location` (same- or cross-origin).
    Redirect(String),
    /// `200` with a model-list JSON body (valid for both entry points).
    ModelList200,
}

/// Decision function for one accepted request: (hit index, request line).
type Responder = Arc<dyn Fn(usize, &str) -> Reply + Send + Sync>;

/// One accepted request, as the double saw it: the request line, the full
/// head, and the drained `Content-Length` body — kept so a failing assertion
/// can show EXACTLY what happened on the wire instead of a bare hit count.
#[derive(Clone)]
struct Recorded {
    line: String,
    head: String,
    body: Vec<u8>,
}

/// A loopback HTTP double bound to `127.0.0.1:0` (ephemeral port) that can
/// answer redirects. `hits` counts ACCEPTED connections (one per request —
/// every reply closes the connection), `requests` keeps the recorded bytes.
struct RedirectServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl RedirectServer {
    /// Bind, compute this server's base URL, hand it to `make` (so a same-origin
    /// `Location` can be built from the REAL ephemeral port), then accept.
    fn start(make: impl FnOnce(String) -> Responder) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .expect("binding 127.0.0.1 on an ephemeral port must not require an external host");
        listener
            .set_nonblocking(true)
            .expect("the loopback listener must accept non-blocking mode");
        let addr = listener
            .local_addr()
            .expect("a bound loopback listener exposes its local address");
        let base = format!("http://127.0.0.1:{}", addr.port());
        let responder = make(base);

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
                        // One accepted connection == one client request
                        // (every reply carries `Connection: close`).
                        let hit = worker_hits.fetch_add(1, Ordering::SeqCst);
                        serve(stream, &responder, hit, &worker_requests);
                    }
                    Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(ACCEPT_POLL);
                    }
                    // A closed or failing loopback listener ends the double;
                    // it must never spin.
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

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests
            .lock()
            .expect("the loopback double's request log stays readable")
            .clone()
    }

    /// Forensic one-liner for assertion messages: every accepted connection
    /// with its request line and body length, so a failing assertion can show
    /// what actually happened on the wire.
    fn trace(&self) -> String {
        let rendered: Vec<String> = self
            .requests()
            .into_iter()
            .map(|rec| format!("[{} +{}B]", rec.line, rec.body.len()))
            .collect();
        format!("hits={} {}", self.hits(), rendered.join(" || "))
    }
}

impl Drop for RedirectServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Read one request (head + `Content-Length` body), record it, reply per the
/// responder, then close with the MEASURED `ShutdownThenDrain` strategy so a
/// served answer cannot turn into a Windows `WSAECONNRESET`.
fn serve(
    mut stream: TcpStream,
    responder: &Responder,
    hit: usize,
    requests: &Mutex<Vec<Recorded>>,
) {
    // PLATFORM HONESTY: on Windows an accepted socket INHERITS the listener's
    // non-blocking state (POSIX does not) — restore blocking, then bound it.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    if stream.set_nodelay(true).is_err() {
        return;
    }
    if stream.set_read_timeout(Some(READ_TIMEOUT)).is_err() {
        return;
    }
    if stream.set_write_timeout(Some(READ_TIMEOUT)).is_err() {
        return;
    }

    // Incomplete request: dropping the socket IS the answer, nothing recorded.
    let (head, body) = match read_head_body(&mut stream) {
        Some(recorded) => recorded,
        None => return,
    };
    let line = head.lines().next().unwrap_or_default().to_owned();
    requests
        .lock()
        .expect("the loopback double's request log stays writable")
        .push(Recorded {
            line: line.clone(),
            head,
            body,
        });

    let payload = match responder(hit, &line) {
        Reply::Redirect(location) => format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
        Reply::ModelList200 => {
            let body = json!({"data": [{"id": "alpha"}, {"id": "zeta"}]}).to_string();
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }
    };
    if stream.write_all(payload.as_bytes()).is_err() {
        return;
    }
    let _ = stream.flush();

    // Measured close (see module docs): half-close, then wait (bounded) for
    // the peer to hang up so our close cannot find anything unread and turn
    // into an RST that discards the answer we just queued.
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let _ = stream.set_read_timeout(Some(DRAIN_TIMEOUT));
    let mut sink = [0u8; 1024];
    loop {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Read the request head and its `Content-Length` body. Returns `None` when
/// the peer closed before a complete head arrived.
fn read_head_body(stream: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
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
    let mut body = buffer[head_end..].to_vec();
    body.truncate(content_length(&head));
    Some((head, body))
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

/// Run `call` on a worker thread and FAIL the test if it does not return
/// within [`WATCHDOG`]. A hung caller is a failed test, never a stuck CI job.
fn call_within<T, F>(label: &str, call: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let _ = sender.send(call());
    });
    let value = match receiver.recv_timeout(WATCHDOG) {
        Ok(value) => value,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "{label} did not return within {WATCHDOG:?} — it hung toward GENERATION_TIMEOUT \
             (120 s) instead of failing fast"
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{label} panicked on the worker thread instead of returning a verdict")
        }
    };
    let _ = worker.join();
    value
}

// --- HN-RS9-01 (1): a same-origin 307 is followed and the billable body ------
// --- of the POST is re-sent byte-for-byte.                                   ---

#[test]
fn same_origin_307_is_followed_and_the_post_body_is_re_sent() {
    let _gate = gate();
    let server = RedirectServer::start(|base| {
        let redirect_to = format!("{base}/redirected");
        Arc::new(move |hit: usize, _line: &str| {
            if hit == 0 {
                Reply::Redirect(redirect_to.clone())
            } else {
                Reply::ModelList200
            }
        })
    });
    let base = server.base_url();

    let outcome = call_within("post_completion(same-origin 307)", {
        let base = base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&base, Some(SENTINEL_KEY), &payload)
        }
    });
    outcome.expect("a same-origin redirect must be followed to a 200");

    assert_eq!(
        server.hits(),
        2,
        "exactly the original POST and its redirected follow; {}",
        server.trace()
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{}", server.trace());
    assert_eq!(
        requests[0].line,
        "POST /chat/completions HTTP/1.1",
        "first hop is the billable endpoint; {}",
        server.trace()
    );
    assert_eq!(
        requests[1].line,
        "POST /redirected HTTP/1.1",
        "the 307 Location must be followed within the same origin; {}",
        server.trace()
    );
    assert!(
        !requests[0].body.is_empty(),
        "the billable body must actually ride the wire"
    );
    assert_eq!(
        requests[0].body, requests[1].body,
        "a 307 must re-send the billable body byte-for-byte"
    );
    // Same origin keeps `Authorization` (reqwest strips it only cross-host);
    // this pins that the followed hop is genuinely same-origin and still
    // authenticated.
    assert!(
        requests[1]
            .head
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {SENTINEL_KEY}")),
        "the followed hop must keep the Authorization header; head={:?}",
        requests[1].head
    );
}

// --- HN-RS9-01 (2): a cross-origin redirect NEVER leaves the first listener --
// --- and is terminal (billable POST attempt count 1, zero on listener 2). ----

#[test]
fn cross_origin_redirect_never_touches_the_second_listener_and_is_terminal() {
    let _gate = gate();
    // Listener 2: the victim — it must see ZERO requests.
    let victim =
        RedirectServer::start(|_| Arc::new(|_hit: usize, _line: &str| Reply::ModelList200));
    let victim_base = victim.base_url();
    // Listener 1: every answer redirects cross-origin (different PORT ⇒
    // different origin, even though both are 127.0.0.1).
    let source = RedirectServer::start(move |_| {
        let target = format!("{victim_base}/steal");
        Arc::new(move |_hit: usize, _line: &str| Reply::Redirect(target.clone()))
    });
    let source_base = source.base_url();

    let outcome = call_within("post_completion(cross-origin 307)", {
        let source_base = source_base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&source_base, Some(SENTINEL_KEY), &payload)
        }
    });
    let error = outcome.expect_err("a cross-origin redirect must be refused, not followed");
    // D11: the terminal verdict must be payload/URL-free — no host, no path,
    // no key can leak through the new redirect refusal path.
    assert_eq!(
        format!("{error:?}"),
        "Definitive(HttpStatus(307))",
        "the refused 307 must classify terminal AND leak nothing"
    );
    assert_eq!(
        source.hits(),
        1,
        "the billable POST attempt count must be exactly 1; {}",
        source.trace()
    );
    assert_eq!(
        victim.hits(),
        0,
        "zero requests observed on the second listener; {}",
        victim.trace()
    );

    // The idempotent GET is terminal too: `Definitive` is never replayed.
    let get = call_within("fetch_models(cross-origin 307)", {
        let source_base = source_base.clone();
        move || fetch_models(&source_base, None)
    });
    let get_error = get.expect_err("a cross-origin redirect on GET must be refused too");
    assert_eq!(format!("{get_error:?}"), "Definitive(HttpStatus(307))");
    assert_eq!(
        source.hits(),
        2,
        "one attempt per call — Definitive is never replayed; {}",
        source.trace()
    );
    assert_eq!(victim.hits(), 0, "{}", victim.trace());
}

// --- HN-RS9-01 (3): a 4-hop same-origin chain terminates after exactly -------
// --- three followed hops (the 4th redirect is refused, never unbounded). -----
//
// Flake honesty (documented wl-http loopback ~9% Windows RST): this is an
// IDEMPOTENT GET, so a mid-chain Transport blip triggers `call_idempotent_get`'s
// ONE allowed replay and re-runs the chain — inflating raw hit counts. The
// security property is therefore pinned on hop DEPTH (never requests `/hop/4`),
// which holds under replay, plus a bounded hit ceiling (one chain of 4 + at
// most one replay); the terminal verdict is retry-independent because a replay
// re-walks to the same refused 307.

#[test]
fn four_hop_same_origin_chain_is_terminal_after_exactly_three_follows() {
    let _gate = gate();
    let server = RedirectServer::start(|base| {
        Arc::new(move |_hit: usize, line: &str| {
            // Depth from the REQUESTED path (not the hit index), so a replay
            // cannot shift the chain: /models → /hop/1 → /hop/2 → /hop/3 → …
            let depth = line
                .split_whitespace()
                .nth(1)
                .and_then(|path| path.strip_prefix("/hop/"))
                .and_then(|hop| hop.parse::<u32>().ok())
                .unwrap_or(0);
            Reply::Redirect(format!("{base}/hop/{}", depth + 1))
        })
    });
    let base = server.base_url();

    let outcome = call_within("fetch_models(4-hop chain)", move || {
        fetch_models(&base, None)
    });
    let error = outcome.expect_err("an endless same-origin chain must terminate");
    assert_eq!(format!("{error:?}"), "Definitive(HttpStatus(307))");

    let requests = server.requests();
    let lines: Vec<&str> = requests.iter().map(|rec| rec.line.as_str()).collect();
    // THE cap pin: the 4th redirect is never followed — no request may ever
    // reach depth 4, replay or not. An off-by-one policy (<= 4) or an
    // unbounded follow surfaces here immediately.
    assert!(
        !lines.iter().any(|line| line.contains("/hop/4")),
        "the 4th same-origin redirect must be refused (max depth = /hop/3); got {lines:?}"
    );
    // …and the cap is not over-tight: three follows really happen.
    assert!(
        lines.iter().any(|line| line.contains("/hop/3")),
        "three same-origin follows must actually happen; got {lines:?}"
    );
    // Bounded traffic: one full chain (4 requests) plus at most the single
    // idempotent replay `call_idempotent_get` allows after a Transport blip.
    assert!(
        server.hits() <= 8,
        "chain traffic must stay bounded (4 + at most one idempotent replay); {}",
        server.trace()
    );
}

// --- HN-RS9-02 (4): a whitespace-only key contributes NOTHING to the wire ----
// --- and the outcome is byte-identical to keyless (V3/V4 style). -------------

#[test]
fn whitespace_only_key_is_byte_identical_to_keyless_on_the_wire() {
    let _gate = gate();
    let server =
        RedirectServer::start(|_| Arc::new(|_hit: usize, _line: &str| Reply::ModelList200));
    let base = server.base_url();

    let keyless = call_within("post_completion(keyless)", {
        let base = base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&base, None, &payload)
        }
    })
    .expect("keyless must succeed");
    let blank = call_within("post_completion(whitespace key)", {
        let base = base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&base, Some(" \t \r\n "), &payload)
        }
    })
    .expect("a whitespace-only key must behave exactly like keyless");

    // V3/V4 style: byte-identical Debug to the keyless outcome.
    assert_eq!(
        format!("{keyless:?}"),
        format!("{blank:?}"),
        "a whitespace-only key must not change the outcome at all"
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{}", server.trace());
    assert!(
        !requests[1]
            .head
            .to_ascii_lowercase()
            .contains("authorization:"),
        "a whitespace-only key must contribute NOTHING to the wire; head={:?}",
        requests[1].head
    );
    assert_eq!(
        requests[0].head, requests[1].head,
        "the whitespace-key request must be byte-identical to keyless"
    );
}

// --- HN-RS9-02 (5): a padded key is sent TRIMMED as the Bearer value. --------

#[test]
fn padded_key_is_sent_exactly_trimmed_as_the_bearer_value() {
    let _gate = gate();
    let server =
        RedirectServer::start(|_| Arc::new(|_hit: usize, _line: &str| Reply::ModelList200));
    let base = server.base_url();

    call_within("post_completion(padded key)", {
        let base = base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&base, Some("  sk-pad-sentinel  "), &payload)
        }
    })
    .expect("a padded key must still authenticate");

    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{}", server.trace());
    let auth_line = requests[0]
        .head
        .lines()
        .map(|line| line.trim_end())
        .find(|line| {
            line.trim_start()
                .to_ascii_lowercase()
                .starts_with("authorization:")
        })
        .unwrap_or_else(|| {
            panic!(
                "a non-empty key must ship an Authorization header; {}",
                server.trace()
            )
        });
    assert_eq!(
        auth_line.to_ascii_lowercase(),
        "authorization: bearer sk-pad-sentinel",
        "the Bearer value must be sent EXACTLY trimmed (no padding survives)"
    );
}

// --- HN-RS9-02: an interior CRLF is refused by HeaderValue BEFORE any --------
// --- socket write (injection proof unchanged by the trim). -------------------

#[test]
fn interior_crlf_key_is_refused_before_any_socket_write() {
    let _gate = gate();
    let server =
        RedirectServer::start(|_| Arc::new(|_hit: usize, _line: &str| Reply::ModelList200));
    let base = server.base_url();

    let outcome = call_within("post_completion(interior CRLF key)", {
        let base = base.clone();
        move || {
            let payload = json!({"model": "wl-qa", "messages": []});
            post_completion(&base, Some("sk-x\r\nX-evil: 1"), &payload)
        }
    });
    let error =
        outcome.expect_err("a key with an interior CRLF must be refused as a permanent verdict");
    assert_eq!(
        format!("{error:?}"),
        "Definitive(InvalidRequest)",
        "header injection stays a Definitive rejection"
    );
    assert_eq!(
        server.hits(),
        0,
        "the refusal must happen BEFORE any socket write; {}",
        server.trace()
    );
}
