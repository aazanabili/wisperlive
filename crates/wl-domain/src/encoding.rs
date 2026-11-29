//! Standard padded base64 (encode only) — the ONE encoding copy for the
//! workspace (plan rust-rewrite-phase13-chunked, step 13.1).
//!
//! WHY this crate: the chat transcription path must base64-encode WAV bytes
//! before they enter a JSON payload, and `wl-protector` already ships a
//! byte-identical hand-rolled encoder (Phase 1 allowed no base64 crate).
//! Rather than keep two drifting copies, the domain owns the algorithm and
//! the protector DELEGATES to it — QA pins both names to one output.
//!
//! Pure arithmetic over bytes: NO I/O, NO logging, NO allocation surprises
//! (`4 * ceil(n/3)` characters, standard `+/` alphabet, `=` padding).

/// Standard base64 alphabet (RFC 4648 §4) — the padded, URL-unsafe form
/// Python `base64.b64encode` emits.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64 of `input` (Python `base64.b64encode(...)`).
///
/// Byte-identical to the algorithm `wl-protector::base64_obfuscation` used
/// before the one-copy refactor: every 3-byte group becomes 4 characters,
/// and a partial tail group is padded with `=`. Total by construction — no
/// input can fail.
pub fn base64_encode(input: &[u8]) -> String {
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).map_or(0, |byte| u32::from(*byte));
        let third = chunk.get(2).map_or(0, |byte| u32::from(*byte));
        let group = (first << 16) | (second << 8) | third;
        output.push(char::from(ALPHABET[((group >> 18) as usize) & 0x3F]));
        output.push(char::from(ALPHABET[((group >> 12) as usize) & 0x3F]));
        if chunk.len() > 1 {
            output.push(char::from(ALPHABET[((group >> 6) as usize) & 0x3F]));
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(char::from(ALPHABET[(group as usize) & 0x3F]));
        } else {
            output.push('=');
        }
    }
    output
}
