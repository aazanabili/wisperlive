//! Token-timestamp to `WordSpan` extraction for `whisper.cpp` LA-2 streaming.

use whisper_rs::{WhisperContext, WhisperState};
use wl_app::{AsrFailure, WordSpan};

pub(crate) fn extract_word_spans(
    context: &WhisperContext,
    state: &WhisperState,
) -> Result<Vec<WordSpan>, AsrFailure> {
    let eot = context.token_eot();
    let mut words = Vec::new();
    let mut current_text = String::new();
    let mut current_start_ms = 0_i64;
    let mut current_end_ms = 0_i64;

    for segment in state.as_iter() {
        let seg_start_ms = segment.start_timestamp().max(0).saturating_mul(10);
        let seg_end_ms = segment
            .end_timestamp()
            .max(0)
            .saturating_mul(10)
            .max(seg_start_ms);
        for idx in 0..segment.n_tokens() {
            let Some(token) = segment.get_token(idx) else {
                continue;
            };
            if token.token_id() >= eot {
                continue;
            }
            let piece = token
                .to_str_lossy()
                .map_err(|_| AsrFailure::BackendUnavailable)?;
            if piece.starts_with("<|") && piece.ends_with("|>") {
                continue;
            }
            let data = token.token_data();
            let mut tok_start_ms = data.t0.max(0).saturating_mul(10);
            let mut tok_end_ms = data.t1.max(0).saturating_mul(10);
            if tok_start_ms == 0 && tok_end_ms == 0 {
                tok_start_ms = seg_start_ms;
                tok_end_ms = seg_end_ms;
            }
            tok_end_ms = tok_end_ms.max(tok_start_ms);

            if piece.starts_with(char::is_whitespace) {
                flush_word(
                    &mut words,
                    &mut current_text,
                    current_start_ms,
                    current_end_ms,
                );
                let trimmed = piece.trim_start();
                if !trimmed.is_empty() {
                    current_start_ms = tok_start_ms;
                    current_end_ms = tok_end_ms;
                    current_text.push_str(trimmed);
                }
            } else if piece.trim().is_empty() {
                flush_word(
                    &mut words,
                    &mut current_text,
                    current_start_ms,
                    current_end_ms,
                );
            } else {
                if current_text.is_empty() {
                    current_start_ms = tok_start_ms;
                    current_end_ms = tok_end_ms;
                } else {
                    current_end_ms = current_end_ms.max(tok_end_ms);
                }
                current_text.push_str(&piece);
            }
        }
    }
    flush_word(
        &mut words,
        &mut current_text,
        current_start_ms,
        current_end_ms,
    );
    Ok(words)
}

fn flush_word(words: &mut Vec<WordSpan>, text: &mut String, start_ms: i64, end_ms: i64) {
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        words.push(WordSpan {
            start_ms: start_ms.max(0),
            end_ms: end_ms.max(start_ms.max(0)),
            text: trimmed.to_owned(),
        });
    }
    text.clear();
}
