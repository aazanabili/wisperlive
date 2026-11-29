//! `La2State` — the pure LocalAgreement-2 confirmation step for LIVE local
//! dictation (plan rust-rewrite-phase17-live, step 17.1; proposal a6-live
//! §3.3; Python `live_local_engine._advance`/`_emit_confirmed` L232-280).
//!
//! WHY: live mode types CONFIRMED phrases while recording — only the
//! word-level longest common prefix of TWO consecutive hypotheses over the
//! SAME tail is ever emitted (U6 raw + honest streaming), the confirmed audio
//! is scrolled out by the last confirmed word's END timestamp (word-precise,
//! no blind overlap), and the tail is capped at [`MAX_TAIL_S`] (D5/D12).
//!
//! Purity: no clock, no I/O, no threads — `rtf` and `confirm_all` arrive as
//! arguments and every mutation is total (N1).

use crate::dictation::{EmissionOut, WordSpan};

use super::{adaptive_interval, BYTES_PER_S, DEFAULT_INTERVAL, MAX_TAIL_S};

/// Rolling LA-2 state: the audio tail since the last confirmation, the
/// previous hypothesis (tail-relative words), and the current adaptive
/// cadence (seconds — re-evaluated after EVERY decode, §3.3).
#[derive(Debug, Clone)]
pub struct La2State {
    tail: Vec<u8>,
    prev: Vec<WordSpan>,
    interval: f64,
}

impl Default for La2State {
    fn default() -> Self {
        Self {
            tail: Vec::new(),
            prev: Vec::new(),
            interval: DEFAULT_INTERVAL,
        }
    }
}

impl La2State {
    /// Fresh state at the default cadence ([`DEFAULT_INTERVAL`], §3.3).
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one capture block (Python `push_audio` → `self._tail +=`).
    pub fn push(&mut self, pcm16: &[u8]) {
        self.tail.extend_from_slice(pcm16);
    }

    /// Snapshot of the tail for decoding OUTSIDE the state lock (D12
    /// hazard: never hold a lock across a decode — Python L196-197).
    pub fn snapshot(&self) -> Vec<u8> {
        self.tail.clone()
    }

    /// Current tail audio in seconds (cap checks + scroll math).
    pub fn tail_seconds(&self) -> f64 {
        self.tail.len() as f64 / BYTES_PER_S as f64
    }

    /// Current adaptive cadence in seconds (the decode thread's due-time).
    pub fn interval(&self) -> f64 {
        self.interval
    }

    /// Any audio awaits confirmation? The decode thread waits INDEFINITELY
    /// when empty (Python L195 `timeout=None`) — a push wakes it.
    pub fn tail_is_empty(&self) -> bool {
        self.tail.is_empty()
    }

    /// One LA-2 step (Python `_advance`): confirm → emit → scroll the tail,
    /// or replace `prev` (a non-confirming decode still REPLACES the previous
    /// hypothesis so a flip can never confirm against a stale,
    /// non-adjacent hypothesis — L249). `confirm_all` is the flush/VAD
    /// confirm-all path (prefers the current hypothesis, falls back to the
    /// last agreed remainder — engine output only, never invented text).
    ///
    /// Returns the ONE emission to deliver (caller emits — delivery order
    /// stays outside this pure core), or `None`. The cadence is re-evaluated
    /// after EVERY step (L256-258); `None` RTF keeps the current interval
    /// (honest unknown, never a fabricated number).
    pub fn advance(
        &mut self,
        hyp: Vec<WordSpan>,
        confirm_all: bool,
        rtf: Option<f64>,
    ) -> Option<EmissionOut> {
        let cap_reached = self.tail_seconds() >= MAX_TAIL_S;
        let confirmed = if confirm_all {
            if hyp.is_empty() {
                self.prev.clone()
            } else {
                hyp.clone()
            }
        } else {
            let mut agreed = lcp(&self.prev, &hyp);
            if agreed.is_empty() && cap_reached {
                agreed = hyp.clone(); // D5/D12 cap: force-confirm current hypothesis
            }
            agreed
        };

        let emission = if confirmed.is_empty() {
            // LA-2 HAZARD: compare CONSECUTIVE hypotheses over the SAME tail —
            // no agreement replaces `prev` (Python L249), and cap + EMPTY
            // hypothesis trims the oldest half: bounded memory without
            // inventing text (D5, L250-253).
            self.prev = hyp;
            if cap_reached && self.prev.is_empty() {
                let half = self.tail.len() / 2;
                self.tail.drain(..half);
            }
            None
        } else {
            let rest = if hyp.is_empty() {
                confirmed.clone()
            } else {
                hyp
            };
            self.emit_confirmed(confirmed, rest, confirm_all)
        };

        if let Some(interval) = adaptive_interval(self.tail_seconds(), rtf) {
            self.interval = interval;
        }
        emission
    }

    /// Scroll + rebase (Python `_emit_confirmed` L260-280): whitespace-only
    /// confirmations return `None` WITHOUT touching state (L264-265 never
    /// emit or scroll empties); otherwise drop the tail through the last
    /// confirmed word's END, rebase the surviving `rest` words to the new
    /// tail origin, and emit the RAW confirmed words (U6/D2: engine words
    /// verbatim, whitespace-joined only).
    fn emit_confirmed(
        &mut self,
        confirmed: Vec<WordSpan>,
        rest: Vec<WordSpan>,
        final_flag: bool,
    ) -> Option<EmissionOut> {
        let text = confirmed
            .iter()
            .map(|word| word.text.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            return None;
        }
        let last = confirmed.last()?;
        // N1: negative/absurd timings clamp instead of underflowing — real
        // adapters produce monotonic non-negative offsets.
        let end_bytes = (last.end_ms.max(0) as usize).saturating_mul(BYTES_PER_S) / 1000;
        let drop = self.tail.len().min(end_bytes);
        self.tail.drain(..drop);
        let keep_ms = (drop * 1000 / BYTES_PER_S) as i64;
        self.prev = rest
            .iter()
            .filter(|word| word.start_ms >= keep_ms)
            .map(|word| WordSpan {
                start_ms: word.start_ms - keep_ms,
                end_ms: word.end_ms - keep_ms,
                text: word.text.clone(),
            })
            .collect();

        Some(EmissionOut {
            text,
            is_final: final_flag,
            words: confirmed,
            ..EmissionOut::default()
        })
    }
}

/// Word-level longest common prefix of TWO consecutive hypotheses (Python
/// `_lcp` L75-82): a prefix is CONFIRMED only when both agree on it —
/// diverging words stay untyped. Comparison normalizes with `trim` +
/// `to_lowercase` (Rust std has no `casefold`; the two agree on
/// ASCII/Latin-1 transcripts and diverge only on a handful of exotic
/// codepoints, where this may confirm slightly LESS — the conservative
/// direction for U6).
fn lcp(prev: &[WordSpan], hyp: &[WordSpan]) -> Vec<WordSpan> {
    let limit = prev.len().min(hyp.len());
    let mut count = 0;
    while count < limit && normalized(&prev[count]) == normalized(&hyp[count]) {
        count += 1;
    }
    hyp[..count].to_vec()
}

fn normalized(word: &WordSpan) -> String {
    word.text.trim().to_lowercase()
}
