//! In-memory PCM→WAV shaping — Python `pcm_stream.pcm16_to_wav_bytes`
//! parity (plan rust-rewrite-phase13-chunked, step 13.1).
//!
//! WHY: both chunked wire paths (Groq multipart and the classic chat
//! `input_audio` part) must see BYTE-IDENTICAL WAV containers, and the
//! container is pure arithmetic over the sample bytes. The header is the
//! canonical 44-byte RIFF form Python's stdlib `wave` module emits for
//! `nchannels=1, sampwidth=2, framerate=sample_rate` (verified byte-exact
//! against `wave` for empty, even, and odd-length input).
//!
//! D10: audio lives in memory ONLY — this module performs NO `std::fs`, NO
//! sockets, NO logging, and never writes a byte to any sink (plan binding).

/// Python `pcm_stream.SAMPLE_RATE` — the recorder's fixed mono rate.
pub const PCM_SAMPLE_RATE_HZ: u32 = 16_000;

/// Bytes of a canonical WAV header (`RIFF`/`WAVE`/`fmt `/`data`, PCM only).
pub const WAV_HEADER_BYTES: usize = 44;

/// s16le mono PCM → in-memory WAV container (stdlib `wave` parity, NO disk).
///
/// Layout (little-endian throughout, byte-exact with Python `wave`):
/// `"RIFF" | (36 + data_len) u32 | "WAVE" | "fmt " | 16 | 1 | 1 | rate |
/// rate * 2 | 2 | 16 | "data" | data_len u32 | pcm`
///
/// Total by construction: no input can fail, no input is dropped (an
/// odd-length buffer is carried through exactly like Python's `writeframes`),
/// and the returned vector owns exactly `WAV_HEADER_BYTES + pcm16.len()`
/// bytes.
pub fn pcm16_to_wav_bytes(pcm16: &[u8], sample_rate: u32) -> Vec<u8> {
    // RIFF is a 32-bit format: an impossible oversized buffer is clamped so
    // the arithmetic below can never overflow-panic (the domain's total-fn
    // rule) — real input is bounded by the H1 audio cap long before this.
    let data_len = u32::try_from(pcm16.len()).unwrap_or(u32::MAX - 36);
    let mut out = Vec::with_capacity(WAV_HEADER_BYTES + pcm16.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36_u32 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes()); // fmt chunk size (PCM)
    out.extend_from_slice(&1_u16.to_le_bytes()); // wFormatTag = WAVE_FORMAT_PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // nChannels = mono
    out.extend_from_slice(&sample_rate.to_le_bytes()); // nSamplesPerSec
    out.extend_from_slice(&sample_rate.saturating_mul(2).to_le_bytes()); // nAvgBytesPerSec
    out.extend_from_slice(&2_u16.to_le_bytes()); // nBlockAlign (16-bit mono)
    out.extend_from_slice(&16_u16.to_le_bytes()); // wBitsPerSample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm16);
    out
}

/// s16le mono PCM → sample values for the local ASR seam (plan
/// rust-rewrite-phase14-local, step 14.1) — the same numbers Python's
/// in-memory WAV round trip hands to `WhisperModel.transcribe`.
///
/// `chunks_exact(2)` DROPS a trailing odd byte: `SegmentIn.pcm16` coming
/// from `pcm_stream` is always even-length, so no real input is truncated
/// (an odd tail has no partner sample and would be ambiguous anyway).
/// Empty in → empty out; no input can fail (domain total-fn rule).
pub fn pcm16_to_samples(pcm16: &[u8]) -> Vec<i16> {
    pcm16
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}
