//! Pure Silero-VAD pause/onset segmentation state machine (`vad_segmenter.py` parity, D5/D8).
//!
//! Zero ONNX/torch/IO dependencies: scores arrive from an injected closure over
//! 512-sample windows so segment boundaries and hysteresis are 100% headlessly testable.

use crate::pcm::PCM_SAMPLE_RATE_HZ;

pub const VAD_SAMPLE_RATE: usize = PCM_SAMPLE_RATE_HZ as usize;
pub const WINDOW_SAMPLES: usize = 512;
pub const WINDOW_BYTES: usize = WINDOW_SAMPLES * 2;
pub const DEFAULT_THRESHOLD: f32 = 0.5;
pub const DEFAULT_ONSET_WINDOWS: usize = 3;
pub const DEFAULT_PAUSE_WINDOWS: usize = 16;
pub const MAX_UNIT_S: f64 = 30.0;
pub const MAX_MERGE_PAUSE_S: f64 = 2.0;

/// Absolute byte range `[start_byte, end_byte)` of one completed speech span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawSpan {
    pub start_byte: usize,
    pub end_byte: usize,
}

impl RawSpan {
    pub fn duration_s(&self) -> f64 {
        if self.end_byte <= self.start_byte {
            0.0
        } else {
            (self.end_byte - self.start_byte) as f64 / (VAD_SAMPLE_RATE as f64 * 2.0)
        }
    }
}

/// Decode one s16le byte slice into normalized float samples in `[-1.0, 1.0]`.
pub fn window_floats(pcm16_window: &[u8]) -> Vec<f32> {
    pcm16_window
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
        .collect()
}

/// Configurable thresholds for [`VadSegmenter`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadConfig {
    pub threshold: f32,
    pub onset_windows: usize,
    pub pause_windows: usize,
    pub min_segment_s: f64,
    pub sample_rate: usize,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_THRESHOLD,
            onset_windows: DEFAULT_ONSET_WINDOWS,
            pause_windows: DEFAULT_PAUSE_WINDOWS,
            min_segment_s: 0.0,
            sample_rate: VAD_SAMPLE_RATE,
        }
    }
}

/// Offset-only pause segmenter mirroring Python `vad_segmenter.VadSegmenter`.
#[derive(Debug, Clone)]
pub struct VadSegmenter {
    threshold: f32,
    onset_windows: usize,
    pause_windows: usize,
    min_bytes: usize,
    sample_rate: usize,
    window_buf: Vec<u8>,
    stream_offset: usize,
    unit_start: Option<usize>,
    first_hit: Option<usize>,
    onset_hits: usize,
    pause_hits: usize,
    pause_run_start: Option<usize>,
}

impl VadSegmenter {
    pub fn new(config: VadConfig) -> Self {
        let rate = config.sample_rate.max(1);
        let min_bytes = (config.min_segment_s.max(0.0) * (rate as f64) * 2.0) as usize;
        Self {
            threshold: if config.threshold.is_finite() {
                config.threshold
            } else {
                DEFAULT_THRESHOLD
            },
            onset_windows: config.onset_windows.max(1),
            pause_windows: config.pause_windows.max(1),
            min_bytes,
            sample_rate: rate,
            window_buf: Vec::with_capacity(WINDOW_BYTES * 2),
            stream_offset: 0,
            unit_start: None,
            first_hit: None,
            onset_hits: 0,
            pause_hits: 0,
            pause_run_start: None,
        }
    }

    pub fn bytes_fed(&self) -> usize {
        self.stream_offset
    }

    /// Consume one PCM16 capture block and return spans completed within it.
    pub fn feed<F>(&mut self, block: &[u8], scorer: &mut F) -> Vec<RawSpan>
    where
        F: FnMut(&[f32]) -> f32,
    {
        self.stream_offset = self.stream_offset.saturating_add(block.len());
        self.window_buf.extend_from_slice(block);
        let mut completed = Vec::new();
        while self.window_buf.len() >= WINDOW_BYTES {
            let window: Vec<u8> = self.window_buf.drain(..WINDOW_BYTES).collect();
            let window_start = self
                .stream_offset
                .saturating_sub(self.window_buf.len())
                .saturating_sub(WINDOW_BYTES);
            let samples = window_floats(&window);
            let raw_score = scorer(&samples);
            let score = if raw_score.is_finite() {
                raw_score.clamp(0.0, 1.0)
            } else {
                0.0
            };
            if let Some(span) = self.on_window(score >= self.threshold, window_start) {
                completed.push(span);
            }
        }
        completed
    }

    fn on_window(&mut self, speaking: bool, window_start: usize) -> Option<RawSpan> {
        let mut span = None;
        if speaking {
            self.pause_hits = 0;
            self.pause_run_start = None;
            if let Some(start) = self.unit_start {
                let max_unit_bytes = (MAX_UNIT_S * (self.sample_rate as f64) * 2.0) as usize;
                if window_start.saturating_sub(start) >= max_unit_bytes {
                    span = Some(RawSpan {
                        start_byte: start,
                        end_byte: window_start,
                    });
                    self.unit_start = Some(window_start);
                }
            } else {
                if self.first_hit.is_none() {
                    self.first_hit = Some(window_start);
                }
                self.onset_hits += 1;
                if self.onset_hits >= self.onset_windows {
                    self.unit_start = self.first_hit;
                    self.first_hit = None;
                    self.onset_hits = 0;
                }
            }
        } else {
            self.onset_hits = 0;
            self.first_hit = None;
            self.unit_start?;
            if self.pause_hits == 0 {
                self.pause_run_start = Some(window_start);
            }
            self.pause_hits += 1;
            let pause_bytes = self.pause_hits * WINDOW_BYTES;
            let pause_s = pause_bytes as f64 / (self.sample_rate as f64 * 2.0);
            if pause_bytes >= self.pause_windows * WINDOW_BYTES {
                let cut_at = self.pause_run_start.unwrap_or(window_start);
                span = self.close_unit(cut_at, pause_s);
            }
        }
        span
    }

    fn close_unit(&mut self, pause_start: usize, pause_s: f64) -> Option<RawSpan> {
        let start = self.unit_start?;
        if pause_s < MAX_MERGE_PAUSE_S && pause_start.saturating_sub(start) < self.min_bytes {
            return None;
        }
        self.unit_start = None;
        if pause_start <= start {
            return None;
        }
        Some(RawSpan {
            start_byte: start,
            end_byte: pause_start,
        })
    }

    /// End of stream: emit any open speech unit up to pause onset or stream end.
    pub fn flush(&mut self) -> Option<RawSpan> {
        let mut span = None;
        if let Some(start) = self.unit_start {
            if self.stream_offset > start {
                let end = self.pause_run_start.unwrap_or(self.stream_offset);
                if end > start {
                    span = Some(RawSpan {
                        start_byte: start,
                        end_byte: end,
                    });
                }
            }
        }
        self.unit_start = None;
        self.first_hit = None;
        self.onset_hits = 0;
        self.pause_hits = 0;
        self.pause_run_start = None;
        span
    }
}
