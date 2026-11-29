//! `CloudMachine` — the pure live-session reducer (plan
//! rust-rewrite-phase17-live, step 17.1; proposal a6-live §3/§4).
//!
//! One `step(event, now, jitter)` per §3.1 row; every transition is TOTAL
//! (N1): an impossible pair returns `vec![]` instead of panicking (Python's
//! tolerant guards L265-287). No clock reads (`now` is injected), no
//! sockets, no callbacks, no ledger — `step` mutates reducer state and
//! returns [`LiveEffect`]s for the `wl_app` driver to execute.
//!
//! Exhaustion (R5) is STRUCTURAL: the absorbing [`Phase::Degraded`] entry is
//! the single `EmitNotice` site and `step` swallows every later event — the
//! D6 notice fires exactly once (belt: the driver takes-and-NULLs the sink,
//! Python L272).

use crate::dictation::EmissionOut;

use super::{
    backoff_delay, LiveCommand, LiveEffect, LiveEngineKind, LiveEvent, LiveServerEvent, NoticeKind,
    MAX_RECONNECTS,
};

/// Session lifecycle (§3.1). `Armed` = not-yet-started / never-armed;
/// `Closed` is absorbing (R7/M2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Armed,
    Connecting,
    Streaming,
    ReconnectWait,
    Degraded,
    Closed,
}

/// Cloud reducer state (§3 sketch) — private; mutated only through
/// [`CloudMachine::step`] (R1: nothing but `step` moves `reconnects`).
pub struct CloudMachine {
    phase: Phase,
    engine: LiveEngineKind,
    /// Gemini resumption handle (R3): kept iff `resumable` and non-empty,
    /// carried into the next Gemini `Setup` only.
    resumption: Option<String>,
    /// Monotonic per-session reconnect budget (R1) — never reset.
    reconnects: u8,
    /// Backoff delay (ms) of the current ReconnectWait — slept by the reader.
    reconnect_delay: Option<u64>,
    turn_closed: u64, // Gemini flush target / closed-turn counter
    commits: u64,     // OpenAI flush base
    /// OpenAI terminal-item match (§3.2): last committed vs last finalized.
    final_item: Option<String>,
    last_item: Option<String>,
    /// Gemini in-flight signal `interim_at > final_at` (Python L138; the
    /// `0.0` defaults are `unwrap_or(0)` here).
    interim_at: Option<u64>,
    final_at: Option<u64>,
    audio_since_commit: usize, // OpenAI in-flight bytes since last commit
    dead: bool,                // Python's `_dead` — set with `phase = Degraded`
    notice_exhausted: bool,    // D6 exactly-once belt beside the structural guard
}

impl CloudMachine {
    /// Fresh machine in [`Phase::Armed`] (§3.1 row-1 precondition).
    pub fn new(engine: LiveEngineKind) -> Self {
        Self {
            phase: Phase::Armed,
            engine,
            resumption: None,
            reconnects: 0,
            reconnect_delay: None,
            turn_closed: 0,
            commits: 0,
            final_item: None,
            last_item: None,
            interim_at: None,
            final_at: None,
            audio_since_commit: 0,
            dead: false,
            notice_exhausted: false,
        }
    }

    /// The ONE reducer entry point (total, N1): `Close` works from any phase,
    /// the absorbing phases swallow the rest (R5/M2), and `now` (ms) plus the
    /// `jitter` draw are INJECTED — plan binding: no clock, no RNG in here.
    pub fn step(&mut self, event: LiveEvent, now: u64, jitter: f64) -> Vec<LiveEffect> {
        if let LiveEvent::Close = event {
            return self.enter_closed();
        }
        if matches!(self.phase, Phase::Degraded | Phase::Closed) {
            return Vec::new();
        }
        match self.phase {
            Phase::Armed => self.step_armed(event),
            Phase::Connecting => self.step_connecting(event, now, jitter),
            Phase::Streaming => self.step_streaming(event, now, jitter),
            Phase::ReconnectWait => self.step_waiting(event),
            Phase::Degraded | Phase::Closed => Vec::new(),
        }
    }

    /// §3.1 row 1 → `Connecting` + BOTH connect effects (R2); `Setup` carries
    /// the resumption handle (R3).
    fn step_armed(&mut self, event: LiveEvent) -> Vec<LiveEffect> {
        if let LiveEvent::StartSucceeded = event {
            self.phase = Phase::Connecting;
            return vec![
                LiveEffect::OpenConnection,
                LiveEffect::Send(self.setup_command()),
            ];
        }
        Vec::new()
    }

    /// §3.1 `Connecting`: the first frame moves to `Streaming` AND is
    /// processed (Python maps messages regardless of handshake progress).
    /// Socket loss recovers exactly as in `Streaming` — the table lists
    /// those rows under `Streaming`, but Python recovers at ANY point
    /// (L265-287) and `vec![]` would strand a half-open session.
    fn step_connecting(&mut self, event: LiveEvent, now: u64, jitter: f64) -> Vec<LiveEffect> {
        match event {
            LiveEvent::Server(server) => {
                self.phase = Phase::Streaming;
                self.server_effects(server, now)
            }
            LiveEvent::OpenFailed(_) => self.recover(jitter, false),
            LiveEvent::SendFailed | LiveEvent::RecvClosed => self.recover(jitter, true),
            LiveEvent::Flush => self.flush_effects(),
            _ => Vec::new(),
        }
    }

    /// §3.1 `Streaming` — the U6 confirmed-only mapping lives here.
    fn step_streaming(&mut self, event: LiveEvent, now: u64, jitter: f64) -> Vec<LiveEffect> {
        match event {
            LiveEvent::Server(server) => self.server_effects(server, now),
            LiveEvent::SendFailed | LiveEvent::RecvClosed => self.recover(jitter, true),
            LiveEvent::Flush => self.flush_effects(),
            _ => Vec::new(), // RecvIdle: NOT a disconnect (R6, Python L246-247)
        }
    }

    /// §3.1 server rows (engine branch inside `Final`).
    fn server_effects(&mut self, server: LiveServerEvent, now: u64) -> Vec<LiveEffect> {
        match server {
            LiveServerEvent::Final { text, item_id } => {
                self.turn_closed += 1;
                match item_id {
                    Some(id) => self.final_item = Some(id), // OpenAI (L328)
                    None => self.final_at = Some(now),      // Gemini (L305)
                }
                let mut effects = Vec::new();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    effects.push(LiveEffect::EmitConfirmed(EmissionOut {
                        text: trimmed.to_owned(),
                        ..EmissionOut::default()
                    }));
                }
                // Emit BEFORE waking: a flush waiter can never return ahead
                // of the phrase it waited for (§3.2 delivery order).
                effects.push(LiveEffect::WakeFlush);
                effects
            }
            LiveServerEvent::Interim => {
                // Timestamps only, NEVER emitted (U6, Python L309-311).
                self.interim_at = Some(now);
                Vec::new()
            }
            LiveServerEvent::Committed { item_id } => {
                self.commits += 1;
                self.last_item = Some(item_id);
                vec![LiveEffect::WakeFlush]
            }
            LiveServerEvent::TranscriptionFailed { item_id } => {
                // Turn closed, NO transcript emitted (D11, Python L327-333).
                self.turn_closed += 1;
                self.final_item = Some(item_id);
                vec![LiveEffect::WakeFlush]
            }
            LiveServerEvent::ResumptionUpdate { resumable, handle } => {
                if resumable && !handle.is_empty() {
                    self.resumption = Some(handle);
                }
                Vec::new()
            }
            // GoAway informational (R6); ErrorFrame skipped (D11); Delta
            // revises earlier text and is NEVER typed (U6).
            LiveServerEvent::GoAway
            | LiveServerEvent::ErrorFrame { .. }
            | LiveServerEvent::Delta => Vec::new(),
        }
    }

    /// §3.1 `ReconnectWait`: the slept timer starts the next attempt — fresh
    /// connect + first frame (R2/R3). Stale events (a late `RecvClosed`
    /// from the dropped socket, a duplicate timer) are dropped (N1):
    /// re-running them would double-schedule a reconnect.
    fn step_waiting(&mut self, event: LiveEvent) -> Vec<LiveEffect> {
        if let LiveEvent::ReconnectElapsed = event {
            self.phase = Phase::Connecting;
            self.reconnect_delay = None;
            return vec![
                LiveEffect::OpenConnection,
                LiveEffect::Send(self.setup_command()),
            ];
        }
        Vec::new()
    }

    /// §3.1 budget rows (Python `_reconnect` L265-287): the counter
    /// increments ONCE per scheduled attempt (Python increments per
    /// `_reconnect` entry), the delay is computed for that attempt and
    /// persisted for the reader thread to sleep (R4). `socket_was_open`
    /// selects the exact table row: a dead socket closes on the budget
    /// path; a failed open has no socket but cleans up when degrading.
    fn recover(&mut self, jitter: f64, socket_was_open: bool) -> Vec<LiveEffect> {
        if self.reconnects >= MAX_RECONNECTS {
            return self.degrade(socket_was_open);
        }
        self.reconnects += 1;
        let delay_ms = backoff_delay(self.reconnects, jitter);
        self.reconnect_delay = Some(delay_ms);
        self.phase = Phase::ReconnectWait;
        let mut effects = Vec::new();
        if socket_was_open {
            effects.push(LiveEffect::CloseConnection);
        }
        effects.push(LiveEffect::ScheduleReconnect { delay_ms });
        effects
    }

    /// §3.1 `== 3` rows (R5): dead + Degraded + exactly ONE `unit_error`
    /// notice + flush waiters woken — never silent (D6), never failover.
    fn degrade(&mut self, socket_was_open: bool) -> Vec<LiveEffect> {
        self.dead = true;
        self.phase = Phase::Degraded;
        let mut effects = Vec::new();
        if !self.notice_exhausted {
            self.notice_exhausted = true;
            effects.push(LiveEffect::EmitNotice(NoticeKind::UnitError));
        }
        effects.push(LiveEffect::WakeFlush);
        if !socket_was_open {
            effects.push(LiveEffect::CloseConnection);
        }
        effects
    }

    /// §3.2 flush: in-flight only; Gemini ends the audio stream, OpenAI
    /// commits AND resets its counter (Python L145-147 resets even when the
    /// send later fails).
    fn flush_effects(&mut self) -> Vec<LiveEffect> {
        if self.dead || !self.in_flight() {
            return Vec::new();
        }
        match self.engine {
            LiveEngineKind::GeminiLive => vec![LiveEffect::Send(LiveCommand::AudioStreamEnd)],
            LiveEngineKind::OpenAiRealtime => {
                self.audio_since_commit = 0;
                vec![LiveEffect::Send(LiveCommand::Commit)]
            }
        }
    }

    /// §3.1 "any phase" row → `Closed` (M2; the driver drops the emit
    /// callback separately — the reducer never holds callbacks).
    fn enter_closed(&mut self) -> Vec<LiveEffect> {
        self.phase = Phase::Closed;
        self.reconnect_delay = None;
        vec![LiveEffect::CloseConnection]
    }

    /// Fresh setup frame carrying the resumption handle for Gemini ONLY (R3).
    fn setup_command(&self) -> LiveCommand {
        LiveCommand::Setup {
            resumption: match self.engine {
                LiveEngineKind::GeminiLive => self.resumption.clone(),
                LiveEngineKind::OpenAiRealtime => None,
            },
        }
    }

    /// §3.2 in-flight: Gemini `interim_at > final_at` (Python's `0.0`
    /// defaults via `unwrap_or(0)`); OpenAI appended bytes since last commit.
    fn in_flight(&self) -> bool {
        match self.engine {
            LiveEngineKind::GeminiLive => self.interim_at.unwrap_or(0) > self.final_at.unwrap_or(0),
            LiveEngineKind::OpenAiRealtime => self.audio_since_commit > 0,
        }
    }

    /// Socket present ⇔ `Connecting`/`Streaming` (Python's `_ws is not None`).
    pub fn connected(&self) -> bool {
        matches!(self.phase, Phase::Connecting | Phase::Streaming)
    }

    /// Current lifecycle row (`LiveCloudEngine::phase` mirrors it).
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Which engine drives the branches (endpoint/auth + notices).
    pub fn engine(&self) -> LiveEngineKind {
        self.engine
    }

    /// Persisted backoff delay (ms) the reader sleeps (R4); `None` outside
    /// [`Phase::ReconnectWait`].
    pub fn reconnect_delay(&self) -> Option<u64> {
        self.reconnect_delay
    }

    /// §3.2 snapshot — `None` when NOT in-flight (Python L137-141), captured
    /// BEFORE the `Flush` step resets the OpenAI counter.
    pub fn flush_target(&self) -> Option<(u64, u64)> {
        if self.dead || !self.in_flight() {
            return None;
        }
        Some((self.turn_closed + 1, self.commits))
    }

    /// §3.2 completion: Gemini waits on `turn_closed >= target`; OpenAI
    /// matches OUR terminal item by id — cross-turn completion order is NOT
    /// guaranteed (Python L156-159, incl. its `last_item` truthiness).
    pub fn flush_done(&self, target: u64, base: u64) -> bool {
        match self.engine {
            LiveEngineKind::GeminiLive => self.turn_closed >= target,
            LiveEngineKind::OpenAiRealtime => {
                self.commits > base && self.last_item.is_some() && self.last_item == self.final_item
            }
        }
    }

    /// OpenAI push accounting (Python L126-127): ONLY OpenAI counts bytes.
    pub fn note_audio_appended(&mut self, bytes: usize) {
        if self.engine == LiveEngineKind::OpenAiRealtime {
            self.audio_since_commit = self.audio_since_commit.saturating_add(bytes);
        }
    }
}
