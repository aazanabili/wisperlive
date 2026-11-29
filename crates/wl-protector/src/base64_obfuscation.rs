//! Strict standard base64 (padded on encode), DELEGATED to the domain's one
//! encoding copy (plan rust-rewrite-phase13-chunked): the algorithm lives in
//! `wl_domain::encoding::base64_encode` so no second, drifting encoder can
//! ever exist across the workspace (one-copy rule). Decode stays here because
//! only this adapter decodes protected envelopes.
//!
//! Decode contract (A3 §7.1): non-alphabet bytes are rejected (Python
//! `base64.b64decode(..., validate=True)`); missing trailing padding is
//! tolerated (Python `binascii` length leniency); a trailing `=` ends the
//! payload exactly like Python's decoder.

use wl_app::UnprotectError;

pub(crate) fn encode(input: &[u8]) -> String {
    wl_domain::encoding::base64_encode(input)
}

fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(crate) fn decode(input: &str) -> Result<Vec<u8>, UnprotectError> {
    let mut output = Vec::with_capacity(input.len() / 4 * 3 + 3);
    let mut accumulator: u32 = 0;
    let mut sextets: u32 = 0;
    for byte in input.as_bytes() {
        if *byte == b'=' {
            break; // padding terminates the payload (Python parity)
        }
        let value = sextet(*byte).ok_or(UnprotectError::InvalidEncoding)?;
        accumulator = (accumulator << 6) | u32::from(value);
        sextets += 1;
        if sextets == 4 {
            push_triplet(&mut output, accumulator << 8, 3);
            accumulator = 0;
            sextets = 0;
        }
    }
    match sextets {
        0 => Ok(output),
        2 => {
            push_triplet(&mut output, accumulator << 20, 1);
            Ok(output)
        }
        3 => {
            push_triplet(&mut output, accumulator << 14, 2);
            Ok(output)
        }
        // One leftover character can never encode a byte: bad padding.
        _ => Err(UnprotectError::InvalidEncoding),
    }
}

fn push_triplet(output: &mut Vec<u8>, group: u32, bytes: u32) {
    output.push((group >> 24) as u8);
    if bytes > 1 {
        output.push((group >> 16) as u8);
    }
    if bytes > 2 {
        output.push((group >> 8) as u8);
    }
}
