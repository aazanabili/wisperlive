//! Byte-bounded in-memory PCM ring and float-to-s16le block conversion
//! (`pcm_stream.PcmRing` + `audio_recorder._float_block_to_pcm16` parity, D10/D5).
//!
//! Pure data structures: zero I/O, zero threads, zero OS dependencies.

use std::collections::VecDeque;
use std::fmt;

use crate::pcm::PCM_SAMPLE_RATE_HZ;

/// Mono capture channel count.
pub const PCM_CHANNELS: u16 = 1;
/// Audio callback cadence in milliseconds (A6 s2.2).
pub const BLOCK_MS: usize = 20;
/// Samples per 20 ms mono 16 kHz block (320).
pub const BLOCK_SAMPLES: usize = (PCM_SAMPLE_RATE_HZ as usize) * BLOCK_MS / 1000;
/// Bytes per 20 ms s16le mono block (640 B).
pub const BLOCK_BYTES: usize = BLOCK_SAMPLES * 2;
/// Hard 32 MiB ceiling for the in-memory ring (`MAX_PCM_RING_BYTES`, D10/devops U.3).
pub const MAX_PCM_RING_BYTES: usize = 32 * 1024 * 1024;
/// Bounded capture queue capacity (~5 s of 20 ms blocks, A6 s2.2).
pub const BLOCK_QUEUE_MAX: usize = 256;

/// Byte-bounded s16le ring behind `Segment.audio_ref` (D10/devops U.3).
///
/// Oldest blocks are dropped cleanly above `max_bytes` while counting
/// `dropped_bytes` so overflow is always observable (never silent loss).
pub struct PcmRing {
    max_bytes: usize,
    blocks: VecDeque<Vec<u8>>,
    retained: usize,
    base_offset: usize,
    write_offset: usize,
    dropped_bytes: usize,
}

impl fmt::Debug for PcmRing {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // D11: never format retained audio bytes.
        formatter
            .debug_struct("PcmRing")
            .field("max_bytes", &self.max_bytes)
            .field("retained_bytes", &self.retained)
            .field("base_offset", &self.base_offset)
            .field("write_offset", &self.write_offset)
            .field("dropped_bytes", &self.dropped_bytes)
            .finish()
    }
}

impl Default for PcmRing {
    fn default() -> Self {
        Self::with_default_cap()
    }
}

impl PcmRing {
    /// Allocate a ring bounded at `max_bytes` (clamped to `>= 1`).
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            blocks: VecDeque::new(),
            retained: 0,
            base_offset: 0,
            write_offset: 0,
            dropped_bytes: 0,
        }
    }

    /// Standard 32 MiB session ring.
    pub fn with_default_cap() -> Self {
        Self::new(MAX_PCM_RING_BYTES)
    }

    pub fn write_offset(&self) -> usize {
        self.write_offset
    }

    pub fn retained_bytes(&self) -> usize {
        self.retained
    }

    pub fn dropped_bytes(&self) -> usize {
        self.dropped_bytes
    }

    pub fn overflowed(&self) -> bool {
        self.dropped_bytes > 0
    }

    /// Append one PCM16 byte slice, dropping oldest blocks above `max_bytes`.
    pub fn append(&mut self, block: &[u8]) {
        if block.is_empty() {
            return;
        }
        self.blocks.push_back(block.to_vec());
        self.retained = self.retained.saturating_add(block.len());
        self.write_offset = self.write_offset.saturating_add(block.len());
        while self.retained > self.max_bytes {
            let Some(oldest) = self.blocks.pop_front() else {
                break;
            };
            self.retained = self.retained.saturating_sub(oldest.len());
            self.base_offset = self.base_offset.saturating_add(oldest.len());
            self.dropped_bytes = self.dropped_bytes.saturating_add(oldest.len());
        }
    }

    /// Copy `[start, end)` absolute bytes; evicted prefixes return only the surviving tail.
    pub fn read_range(&self, start: usize, end: usize) -> Vec<u8> {
        if end <= start || self.blocks.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(end.saturating_sub(start).min(self.retained));
        let mut cursor = self.base_offset;
        for block in &self.blocks {
            let block_end = cursor.saturating_add(block.len());
            if block_end <= start {
                cursor = block_end;
                continue;
            }
            if cursor >= end {
                break;
            }
            let low = start.saturating_sub(cursor);
            let high = (end - cursor).min(block.len());
            if low < high {
                out.extend_from_slice(&block[low..high]);
            }
            cursor = block_end;
        }
        out
    }

    /// Release retained blocks while preserving cumulative stream offsets.
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.retained = 0;
    }
}

/// Convert normalized `[-1.0, 1.0]` float frames into s16le mono PCM bytes
/// (`audio_recorder._float_block_to_pcm16` parity). Non-finite samples clamp to `0`.
pub fn float_block_to_pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let quantized = (f64::from(clamped) * 32_767.0).round() as i16;
        out.extend_from_slice(&quantized.to_le_bytes());
    }
    out
}
