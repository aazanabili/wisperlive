//! Phase 9 — `wl-http` std-only LOOPBACK transport suite
//! (plan rust-rewrite-phase9-http; Tier 3 verification, `qa-test-assurance`).
//!
//! WHY this suite exists: `privacy_and_preflight.rs` proves the rejections
//! that happen BEFORE a socket, while SecOps finding NV-RS9-01 marks the
//! runtime transport behaviour — real status mapping, real replay counts, a
//! real refused port — as unverified. This file closes exactly that gap with
//! a local HTTP test double.
//!
//! HARD BOUND: the ONLY address ever dialled is `127.0.0.1` (an IP literal,
//! so no resolver is involved) on an ephemeral port bound by THIS process
//! (`TcpListener::bind(("127.0.0.1", 0))`). No external host, no DNS, no new
//! crate — std networking plus the crate's own public API only.
//!
//! NO BLACKHOLE: every server here answers immediately (a short 500, a short
//! 200, or an instant close). Nothing ever sleeps toward `MODELS_TIMEOUT`
//! (15 s) / `GENERATION_TIMEOUT` (120 s); [`WATCHDOG`] is five seconds, so a
//! call that merely waits out its client timeout FAILS instead of hanging CI.
//! The one exception, [`REFUSED_WATCHDOG`], exists only because this Windows
//! host answers a refused LOOPBACK connect after ~2.05 s instead of instantly
//! — still far below the 15 s client deadline the test explicitly asserts.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use wl_domain::wire::MODELS_TIMEOUT;
use wl_http::{fetch_models, post_completion, AttemptFailure, ProviderError};

/// Wall-clock budget for ONE exchange against a server that answers at once.
/// Five seconds is a third of the 15 s client deadline: a verdict inside this
/// budget cannot have been produced by waiting out a timeout, and a call that
/// exceeds it is reported as a hang, never left running.
const WATCHDOG: Duration = Duration::from_secs(5);

/// Budget for the REFUSED-port case only. Measured on this Windows host: a
/// `connect()` to a closed LOOPBACK port is not instant — the OS drops the
/// SYN for ~2.05 s before erroring — and `call_idempotent_get` is allowed
/// that ONE extra attempt, so the worst honest case is ~4.1 s. The budget
/// keeps ~2x headroom over that while staying BELOW `MODELS_TIMEOUT` (15 s),
/// so a build that waited out its client deadline instead of failing fast
/// still fails this test (see the `MODELS_TIMEOUT` assertion below).
const REFUSED_WATCHDOG: Duration = Duration::from_secs(10);

/// Server-side bound on a single `recv`: the double never blocks a client
/// for longer than this, so no test can drift toward the client deadline.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// Bounded wait for the peer to hang up in [`CloseStrategy::ShutdownThenDrain`].
const DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

/// Non-blocking `accept()` poll interval for the server loop.
const ACCEPT_POLL: Duration = Duration::from_millis(2);

/// Refuse to buffer a pathological request head — the double is a test aid,
/// not a parser under test.
const MAX_HEAD_BYTES: usize = 16 * 1024;

/// The one non-empty key used to prove the Authorization header really rides
/// the loopback wire (D2: it is a TEST sentinel, never a live credential).
const SENTINEL_KEY: &str = "sk-qa-loopback-sentinel-9f3";

/// Serializes EVERY loopback exchange in this binary.
///
/// WHY: with all doubles bound at once, the ephemeral port space and the
/// clients' source-port space churn together, so a port just released by one
/// test can be rebound by another while a client of the first is still in
/// flight — a cross-contaminating hit count is then indistinguishable from a
/// policy breach. One exchange at a time removes that class of failure; the
/// HTTP-level assertions below stay byte-for-byte strict.
static GATE: Mutex<()> = Mutex::new(());

fn gate() -> std::sync::MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the double does with a connection it has fully read.
#[derive(Clone, Copy, Debug)]
enum Behavior {
    /// Complete the exchange with this status; `200` carries a JSON body.
    Status(u16),
    /// Read the request, then close WITHOUT any response — a genuine
    /// transport-classified failure (the provider never answered).
    CloseWithoutResponse,
}

/// One accepted connection, as the double saw it: offset from server start,
/// whether a full request head was read, and the head itself. Kept so a
/// failing assertion can show EXACTLY what happened on the wire instead of
/// an unexplained hit count.
#[derive(Clone)]
struct Hop {
    at: Duration,
    head: Option<String>,
}

/// How the double closes a connection once it has answered (or chose not to).
/// Each variant is MEASURED, not guessed — [`LoopbackServer::start`] records
/// the numbers that picked the pairing used here.
#[derive(Clone, Copy, Debug)]
enum CloseStrategy {
    /// Answer, then `close()` at once.
    PlainDrop,
    /// Answer, half-close (`shutdown(Write)`), then wait — bounded by
    /// [`DRAIN_TIMEOUT`] — for the peer to hang up, so our `close()` never
    /// finds unread bytes and never turns into an RST that discards the
    /// response we just queued.
    ShutdownThenDrain,
}

/// A loopback HTTP test double bound to `127.0.0.1:0` (ephemeral port).
///
/// `hits` counts ACCEPTED connections, i.e. real client attempts, which is
/// how the retry ceiling is asserted from outside the policy; `hops` keeps
/// WHAT each connection actually delivered for failure forensics.
struct LoopbackServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    hops: Arc<Mutex<Vec<Hop>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl LoopbackServer {
    /// Pick the close that this host has PROVEN deterministic (measured over
    /// 40 reqwest + 300 raw-socket exchanges per cell, see the notes on each
    /// variant):
    ///
    /// * `Status(_)` → [`CloseStrategy::ShutdownThenDrain`] — a plain `close`
    ///   right after the answer came back `WSAECONNRESET` on ~9 % of
    ///   exchanges (the queued response gets discarded), which would
    ///   misreport a served 200/500 as a transport failure. The half-close +
    ///   drain pair delivered 300/300 raw-socket and 40/40 reqwest exchanges.
    /// * `CloseWithoutResponse` → [`CloseStrategy::PlainDrop`] — there is no
    ///   response to lose, and every close flavour yields the same
    ///   `Transport` verdict; the half-close + drain pair, by contrast, left
    ///   reqwest waiting on a socket that was half-closed without any bytes
    ///   (8/40 waits past 1.5 s).
    fn start(behavior: Behavior) -> Self {
        let strategy = match behavior {
            Behavior::Status(_) => CloseStrategy::ShutdownThenDrain,
            Behavior::CloseWithoutResponse => CloseStrategy::PlainDrop,
        };
        Self::start_with(behavior, strategy)
    }

    fn start_with(behavior: Behavior, strategy: CloseStrategy) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .expect("binding 127.0.0.1 on an ephemeral port must not require an external host");
        listener
            .set_nonblocking(true)
            .expect("the loopback listener must accept non-blocking mode");
        let addr = listener
            .local_addr()
            .expect("a bound loopback listener exposes its local address");

        let hits = Arc::new(AtomicUsize::new(0));
        let hops = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_hits = Arc::clone(&hits);
        let worker_hops = Arc::clone(&hops);
        let worker_stop = Arc::clone(&stop);

        let worker = thread::spawn(move || {
            let started = Instant::now();
            while !worker_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // One accepted connection == one client attempt.
                        worker_hits.fetch_add(1, Ordering::SeqCst);
                        let at = started.elapsed();
                        let index = {
                            let mut log = worker_hops
                                .lock()
                                .expect("the loopback double's hop log stays writable");
                            log.push(Hop { at, head: None });
                            log.len() - 1
                        };
                        let head = serve(stream, behavior, strategy);
                        if let Some(head) = head {
                            let mut log = worker_hops
                                .lock()
                                .expect("the loopback double's hop log stays writable");
                            if let Some(hop) = log.get_mut(index) {
                                hop.head = Some(head);
                            }
                        }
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
            hops,
            stop,
            worker: Some(worker),
        }
    }

    /// Base URL in the exact shape `endpoint()` accepts — loopback only.
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn hops(&self) -> Vec<Hop> {
        self.hops
            .lock()
            .expect("the loopback double's hop log stays readable")
            .clone()
    }

    /// First line (`GET /models HTTP/1.1`) of every request the double read.
    fn request_lines(&self) -> Vec<String> {
        self.heads()
            .iter()
            .map(|head| head.lines().next().unwrap_or_default().to_owned())
            .collect()
    }

    /// Full request head (request line + headers) of every request read.
    fn heads(&self) -> Vec<String> {
        self.hops().into_iter().filter_map(|hop| hop.head).collect()
    }

    /// Forensic one-liner for assertion messages: every accepted connection
    /// with its arrival offset and the FULL head it carried (`<no request
    /// read>` when the peer vanished before a complete head), so a failing
    /// assertion can show what actually happened on the wire.
    fn trace(&self) -> String {
        let rendered: Vec<String> = self
            .hops()
            .into_iter()
            .map(|hop| {
                let head = hop.head.unwrap_or_else(|| "<no request read>".to_owned());
                let flattened = head.replace("\r\n", " | ");
                format!("[+{:?} {flattened}]", hop.at)
            })
            .collect();
        format!("hits={} hops={}", self.hits(), rendered.join(" || "))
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

/// Serve exactly ONE accepted connection: read head + body to completion,
/// answer according to `behavior`, then close per `strategy`. Returns the
/// request head that was read, or `None` when the double could not even get
/// that far — the difference matters when an assertion has to explain an
/// extra (or missing) attempt.
fn serve(mut stream: TcpStream, behavior: Behavior, strategy: CloseStrategy) -> Option<String> {
    // PLATFORM HONESTY: on Windows an accepted socket INHERITS the
    // listener's non-blocking state (POSIX does not), so the first `read`
    // would fail with `WouldBlock` before the request ever arrived. Restore
    // blocking mode, then bound it with the timeouts — the double still
    // cannot block past `READ_TIMEOUT`.
    stream.set_nonblocking(false).ok()?;
    // No Nagle: the answer is two small writes (head + body), and a delayed
    // second write racing our close is how a response gets truncated.
    stream.set_nodelay(true).ok()?;
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(READ_TIMEOUT)).ok()?;

    // Incomplete request: dropping the socket IS the answer, and the hop
    // stays recorded with `head = None` for forensics.
    let mut head = read_head(&mut stream)?;
    match behavior {
        // The socket closes per `strategy` below — EOF before any status
        // line when the behavior is `CloseWithoutResponse`.
        Behavior::CloseWithoutResponse => {}
        Behavior::Status(code) => {
            if write_status(&mut stream, code).is_err() {
                // A failed write would leave the client without a verdict;
                // tag it so a failing assertion can tell "sent" from
                // "never sent".
                head.push_str("<<WRITE-FAILED>>");
            }
        }
    }
    match strategy {
        // Plain `close` right after the answer.
        CloseStrategy::PlainDrop => {}
        // Half-close, then wait (bounded) for the peer to hang up so our
        // `close()` cannot find anything unread and turn into an RST.
        CloseStrategy::ShutdownThenDrain => {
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
    }
    Some(head)
}

/// Read the request head and drain `Content-Length` body bytes. Returns
/// `None` when the peer closed before a complete head arrived.
fn read_head(stream: &mut TcpStream) -> Option<String> {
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
    let mut received = buffer.len();
    while received < expected {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => received += read,
            Err(_) => break,
        }
    }
    Some(head)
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

/// A SHORT response, always: `Content-Length` + `Connection: close` means the
/// client never waits on a stream that could outlive the assertion.
fn write_status(stream: &mut TcpStream, code: u16) -> std::io::Result<()> {
    let (reason, body) = match code {
        200 => (
            "OK",
            // Duplicate id on purpose: `model_ids` must dedupe AND sort.
            json!({"data": [{"id": "zeta"}, {"id": "alpha"}, {"id": "zeta"}]})
                .to_string()
                .into_bytes(),
        ),
        500 => ("Internal Server Error", Vec::new()),
        _ => ("Status", Vec::new()),
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

/// Run `call` on a worker thread and FAIL the test if it does not return
/// within [`WATCHDOG`]. A hung caller is a failed test, never a stuck CI job.
fn call_within<T, F>(label: &str, call: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    call_within_budget(label, WATCHDOG, call)
}

/// [`call_within`] with an explicit budget (only the refused-port case uses
/// one other than [`WATCHDOG`] — see [`REFUSED_WATCHDOG`]).
fn call_within_budget<T, F>(label: &str, budget: Duration, call: F) -> T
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
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "{label} did not return within {budget:?} — it hung toward MODELS_TIMEOUT \
             (15 s) / GENERATION_TIMEOUT (120 s) instead of failing fast"
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("{label} panicked on the worker thread instead of returning a verdict")
        }
    };
    let _ = worker.join();
    value
}

// --- ASSERT 1: a local 500 on GET /models is never replayed -----------------

#[test]
fn local_500_on_get_models_is_definitive_and_runs_exactly_once() {
    let _gate = gate();
    let server = LoopbackServer::start(Behavior::Status(500));
    let base = server.base_url();

    let started = Instant::now();
    let outcome = call_within("fetch_models(local 500)", move || fetch_models(&base, None));
    let elapsed = started.elapsed();

    assert!(
        matches!(
            outcome,
            Err(AttemptFailure::Definitive(ProviderError::HttpStatus(500)))
        ),
        "a completed 500 must classify as Definitive(500), got {outcome:?}; {}",
        server.trace()
    );
    assert!(
        elapsed < WATCHDOG,
        "the 500 verdict took {elapsed:?} — a completed exchange must not stall; {}",
        server.trace()
    );
    assert_eq!(
        server.hits(),
        1,
        "a 5xx is a COMPLETED verdict: the policy allows ZERO replays on GET /models; {}",
        server.trace()
    );
    assert_eq!(
        server.request_lines(),
        vec!["GET /models HTTP/1.1".to_owned()],
        "the double must have seen exactly one GET /models; {}",
        server.trace()
    );
}

// --- ASSERT 1 ceiling: a TRANSPORT failure stops at ONE extra attempt --------

#[test]
fn local_transport_failure_on_get_models_stops_after_the_policy_ceiling() {
    let _gate = gate();
    let server = LoopbackServer::start(Behavior::CloseWithoutResponse);
    let base = server.base_url();

    let started = Instant::now();
    let outcome = call_within("fetch_models(eof)", move || fetch_models(&base, None));
    let elapsed = started.elapsed();

    assert!(
        matches!(outcome, Err(AttemptFailure::Transport(_))),
        "an answered-nothing connection must classify as Transport, got {outcome:?}; {}",
        server.trace()
    );
    assert!(
        elapsed < WATCHDOG,
        "the transport verdict took {elapsed:?} — no timeout may be awaited; {}",
        server.trace()
    );
    assert_eq!(
        server.hits(),
        2,
        "call_idempotent_get permits EXACTLY one extra attempt after a Transport \
         failure — more would exceed the policy; {}",
        server.trace()
    );
    assert_eq!(
        server.request_lines(),
        vec![
            "GET /models HTTP/1.1".to_owned(),
            "GET /models HTTP/1.1".to_owned()
        ],
        "both attempts must be the same idempotent GET /models; {}",
        server.trace()
    );
}

// --- Positive control: the double really answers, so the failures above ------
// --- are discriminating rather than "everything fails against localhost". ----

#[test]
fn local_200_on_get_models_returns_sorted_unique_ids_in_one_attempt() {
    let _gate = gate();
    let server = LoopbackServer::start(Behavior::Status(200));
    let base = server.base_url();

    let outcome = call_within("fetch_models(local 200)", move || fetch_models(&base, None));

    assert_eq!(
        outcome.expect("a local 200 with a JSON body must succeed"),
        vec!["alpha".to_owned(), "zeta".to_owned()],
        "model_ids must sort and de-duplicate across a real exchange; {}",
        server.trace()
    );
    assert_eq!(
        server.hits(),
        1,
        "a successful GET /models must NOT be replayed; {}",
        server.trace()
    );
}

// --- ASSERT 2: a refused port returns quickly as an error --------------------

#[test]
fn refused_loopback_port_returns_an_error_quickly_and_never_waits_out_the_timeout() {
    let _gate = gate();
    // Bind, read the ephemeral port, then DROP the listener: nothing answers.
    let probe = TcpListener::bind(("127.0.0.1", 0)).expect("ephemeral loopback bind must succeed");
    let port = probe
        .local_addr()
        .expect("the probe exposes its local address")
        .port();
    drop(probe);

    let base = format!("http://127.0.0.1:{port}");
    let started = Instant::now();
    let outcome = call_within_budget("fetch_models(refused)", REFUSED_WATCHDOG, move || {
        fetch_models(&base, None)
    });
    let elapsed = started.elapsed();

    assert!(
        matches!(
            outcome,
            Err(AttemptFailure::Transport(ProviderError::Unreachable))
        ),
        "a refused connection is a Transport/Unreachable verdict, got {outcome:?}"
    );
    // Semantic proof of "returns quickly": even WITH the policy's one extra
    // attempt, the whole exchange must finish inside ONE client deadline.
    // An implementation that waited on a blackhole would need >= 15 s for the
    // first attempt alone (>= 30 s with the replay).
    assert!(
        elapsed < Duration::from_secs(MODELS_TIMEOUT),
        "a refused port took {elapsed:?}: it must fail fast, never wait out the \
         {MODELS_TIMEOUT} s client deadline (or 2 x {MODELS_TIMEOUT} s with a replay)"
    );
    assert!(
        elapsed < REFUSED_WATCHDOG,
        "a refused port took {elapsed:?}, past the loopback refusal budget \
         {REFUSED_WATCHDOG:?}"
    );
}

// --- ASSERT 3: POST /chat/completions to a local 500 runs ONCE --------------

#[test]
fn local_500_post_chat_completions_runs_exactly_once() {
    let _gate = gate();
    let server = LoopbackServer::start(Behavior::Status(500));
    let base = server.base_url();
    let payload = json!({"model": "wl-qa", "messages": []});

    let started = Instant::now();
    let outcome = call_within("post_completion(local 500)", move || {
        post_completion(&base, Some(SENTINEL_KEY), &payload)
    });
    let elapsed = started.elapsed();

    assert!(
        matches!(
            outcome,
            Err(AttemptFailure::Definitive(ProviderError::HttpStatus(500)))
        ),
        "a completed 500 must classify as Definitive(500), got {outcome:?}; {}",
        server.trace()
    );
    assert!(
        elapsed < WATCHDOG,
        "the billable POST took {elapsed:?} — GENERATION_TIMEOUT (120 s) must never \
         be awaited against a server that already answered; {}",
        server.trace()
    );
    assert_eq!(
        server.hits(),
        1,
        "a billable POST is NEVER replayed (H6): EXACTLY one attempt; {}",
        server.trace()
    );
    assert_eq!(
        server.request_lines(),
        vec!["POST /chat/completions HTTP/1.1".to_owned()],
        "the double must have seen exactly one POST /chat/completions; {}",
        server.trace()
    );
    // D2 on the wire: a non-empty key really SHIPS as a Bearer header — the
    // privacy suite can only prove it is never LOGGED, not that it is SENT.
    // The request line (method + path) must never carry key material.
    let heads = server.heads();
    assert_eq!(heads.len(), 1, "exactly one request head was recorded");
    assert!(
        heads[0]
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {SENTINEL_KEY}")),
        "the Authorization header did not ride the loopback wire: {:?}",
        heads[0]
    );
    let request_line = server.request_lines()[0].to_ascii_lowercase();
    assert!(
        !request_line.contains(SENTINEL_KEY),
        "key material leaked into the request line: {request_line}"
    );
}

// --- The loopback double honours its own bound: no test may reach 15 s. ------

#[test]
fn whole_suite_stays_far_below_the_client_deadline() {
    let _gate = gate();
    // Every exchange above is asserted individually; this one re-runs the
    // worst case (two attempts) end-to-end and bounds the TOTAL wall clock,
    // proving no scenario in this file is a disguised timeout wait.
    let server = LoopbackServer::start(Behavior::CloseWithoutResponse);
    let base = server.base_url();

    let started = Instant::now();
    let _ = call_within("fetch_models(ceiling)", move || fetch_models(&base, None));
    let elapsed = started.elapsed();

    assert!(
        elapsed < WATCHDOG,
        "the two-attempt ceiling took {elapsed:?}; a blackhole wait is forbidden; {}",
        server.trace()
    );
    assert_eq!(server.hits(), 2, "{}", server.trace());
}
