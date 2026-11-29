//! Phase 21 — pure `wl-domain` session runtime core tests
//! (`session_state`, `pcm_stream`, `vad_segmenter`, `session_config`).

use std::collections::BTreeMap;

use wl_domain::{
    build_session_config, can_transition, dialect_for_preset, float_block_to_pcm16, is_processing,
    legal_triggers, next_state, resolve_transcription_model, set_segment_status, window_floats,
    DegradedNotice, Map, PcmRing, RawSpan, SegmentRecord, SegmentStatus, SessionConfig,
    SessionState, VadConfig, VadSegmenter, Value, ABORT_REASONS, BLOCK_BYTES, BLOCK_MS,
    BLOCK_QUEUE_MAX, BLOCK_SAMPLES, DEFAULT_ONSET_WINDOWS, DEFAULT_PAUSE_WINDOWS,
    DEFAULT_THRESHOLD, DEGRADED_KINDS, MAX_MERGE_PAUSE_S, MAX_PCM_RING_BYTES, MAX_UNIT_S,
    PCM_CHANNELS, QUOTA_OFFERING_OPTIONS, TRIGGERS, VAD_SAMPLE_RATE, WINDOW_BYTES, WINDOW_SAMPLES,
};

const ALL_STATES: [SessionState; 5] = [
    SessionState::Idle,
    SessionState::Recording,
    SessionState::Draining,
    SessionState::Typing,
    SessionState::Aborting,
];

fn pcm16_window_bytes() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(WINDOW_BYTES);
    for _ in 0..WINDOW_SAMPLES {
        bytes.extend_from_slice(&100_i16.to_le_bytes());
    }
    bytes
}

fn feed_windows(config: VadConfig, scores: &[f32]) -> (VadSegmenter, Vec<RawSpan>) {
    let mut vad = VadSegmenter::new(config);
    let block = pcm16_window_bytes();
    let mut idx = 0usize;
    let mut spans = Vec::new();
    for _ in scores {
        let mut produced = vad.feed(&block, &mut |_samples| {
            let score = scores[idx];
            idx += 1;
            score
        });
        spans.append(&mut produced);
    }
    (vad, spans)
}

#[test]
fn session_state_full_5x6_transition_matrix_and_vocab_pins() {
    assert_eq!(
        TRIGGERS,
        [
            "start",
            "stop_requested",
            "all_finals_emitted",
            "done",
            "abort",
            "abort_done",
        ]
    );
    assert_eq!(
        ABORT_REASONS,
        ["user_cancel", "quit", "fatal_error", "backlog_overflow"]
    );
    assert_eq!(
        DEGRADED_KINDS,
        [
            "quota_exhausted",
            "unit_error",
            "focus_changed",
            "queue_overflow",
            "extras_missing",
        ]
    );
    assert_eq!(
        QUOTA_OFFERING_OPTIONS,
        ["local", "finish_at_stop", "abort_with_clipboard"]
    );

    let expected_happy = |state: SessionState, trigger: &str| -> Option<SessionState> {
        if trigger == "abort" {
            return Some(SessionState::Aborting);
        }
        match (state, trigger) {
            (SessionState::Idle, "start") => Some(SessionState::Recording),
            (SessionState::Recording, "stop_requested") => Some(SessionState::Draining),
            (SessionState::Draining, "all_finals_emitted") => Some(SessionState::Typing),
            (SessionState::Typing, "done") => Some(SessionState::Idle),
            (SessionState::Aborting, "abort_done") => Some(SessionState::Idle),
            _ => None,
        }
    };

    for state in ALL_STATES {
        for trigger in TRIGGERS {
            let expected = expected_happy(state, trigger);
            assert_eq!(
                next_state(state, trigger),
                expected,
                "matrix mismatch for ({state:?}, {trigger})"
            );
            assert_eq!(
                can_transition(state, trigger),
                expected.is_some(),
                "can_transition mismatch for ({state:?}, {trigger})"
            );
        }
        assert!(can_transition(state, "abort"));
        assert_eq!(next_state(state, "abort"), Some(SessionState::Aborting));
        assert_eq!(next_state(state, "unknown_trigger"), None);
        assert!(!can_transition(state, ""));
    }

    // Abort from Aborting is idempotent.
    assert_eq!(
        next_state(SessionState::Aborting, "abort"),
        Some(SessionState::Aborting)
    );

    assert!(!is_processing(SessionState::Idle));
    for active in &ALL_STATES[1..] {
        assert!(is_processing(*active));
    }

    assert_eq!(legal_triggers(SessionState::Idle), vec!["start", "abort"]);
    assert_eq!(
        legal_triggers(SessionState::Recording),
        vec!["stop_requested", "abort"]
    );
    assert_eq!(
        legal_triggers(SessionState::Draining),
        vec!["all_finals_emitted", "abort"]
    );
    assert_eq!(legal_triggers(SessionState::Typing), vec!["done", "abort"]);
    assert_eq!(
        legal_triggers(SessionState::Aborting),
        vec!["abort", "abort_done"]
    );

    for (state, raw) in [
        (SessionState::Idle, "idle"),
        (SessionState::Recording, "recording"),
        (SessionState::Draining, "draining"),
        (SessionState::Typing, "typing"),
        (SessionState::Aborting, "aborting"),
    ] {
        assert_eq!(state.as_str(), raw);
        assert_eq!(SessionState::parse(raw), Some(state));
    }
    assert_eq!(SessionState::parse("IDLE"), None);
    assert_eq!(SessionState::parse(""), None);
    assert_eq!(SessionState::parse("paused"), None);

    let notice = DegradedNotice {
        kind: "quota_exhausted".to_owned(),
        engine_id: "groq-whisper".to_owned(),
        reset_hint: "14:05".to_owned(),
        detail: "Quota exhausted".to_owned(),
        options: QUOTA_OFFERING_OPTIONS.to_vec(),
    };
    assert_eq!(notice.options, QUOTA_OFFERING_OPTIONS);
}

#[test]
fn segment_record_transitions_and_d11_error_kind_sanitization() {
    let queued = SegmentRecord::queued("sess-1", 7, 16_000, 48_000, 32_000);
    assert_eq!(queued.session_id, "sess-1");
    assert_eq!(queued.seq, 7);
    assert_eq!(queued.audio_ref, "ring:16000:48000");
    assert_eq!(queued.start_ms, 500);
    assert_eq!(queued.end_ms, 1500);
    assert_eq!(queued.status, SegmentStatus::Queued);
    assert_eq!(queued.status.as_str(), "queued");
    assert!(queued.error_kind.is_empty());

    // Zero bytes_per_second clamps safely without divide-by-zero panic.
    let clamped = SegmentRecord::queued("sess-1", 0, 0, 100, 0);
    assert_eq!(clamped.start_ms, 0);

    let transcribing =
        set_segment_status(&queued, SegmentStatus::Transcribing, Some("ignored_kind"))
            .expect("Queued -> Transcribing must succeed");
    assert_eq!(transcribing.status, SegmentStatus::Transcribing);
    assert_eq!(transcribing.status.as_str(), "transcribing");
    assert!(
        transcribing.error_kind.is_empty(),
        "non-Failed transitions must clear error_kind"
    );

    let confirmed = set_segment_status(&transcribing, SegmentStatus::Confirmed, Some("stale_kind"))
        .expect("Transcribing -> Confirmed must succeed");
    assert_eq!(confirmed.status, SegmentStatus::Confirmed);
    assert_eq!(confirmed.status.as_str(), "confirmed");
    assert!(confirmed.error_kind.is_empty());

    let failed = set_segment_status(
        &transcribing,
        SegmentStatus::Failed,
        Some("LLM_Quota_Error_1"),
    )
    .expect("Transcribing -> Failed with token error_kind must succeed");
    assert_eq!(failed.status, SegmentStatus::Failed);
    assert_eq!(failed.status.as_str(), "failed");
    assert_eq!(failed.error_kind, "LLM_Quota_Error_1");

    let dropped = set_segment_status(&queued, SegmentStatus::Dropped, Some("ignored"))
        .expect("Queued -> Dropped must succeed");
    assert_eq!(dropped.status, SegmentStatus::Dropped);
    assert_eq!(dropped.status.as_str(), "dropped");
    assert!(dropped.error_kind.is_empty());

    let queued_failed = set_segment_status(&queued, SegmentStatus::Failed, Some("QueueError"))
        .expect("Queued -> Failed must succeed");
    assert_eq!(queued_failed.error_kind, "QueueError");

    // Illegal jumps fail closed with None.
    assert!(set_segment_status(&queued, SegmentStatus::Confirmed, None).is_none());
    assert!(set_segment_status(&transcribing, SegmentStatus::Queued, None).is_none());
    assert!(set_segment_status(&transcribing, SegmentStatus::Dropped, None).is_none());
    for terminal in [&confirmed, &failed, &dropped] {
        for target in [
            SegmentStatus::Queued,
            SegmentStatus::Transcribing,
            SegmentStatus::Confirmed,
            SegmentStatus::Failed,
            SegmentStatus::Dropped,
        ] {
            assert!(
                set_segment_status(terminal, target, None).is_none(),
                "terminal status {:?} must reject jump to {:?}",
                terminal.status,
                target
            );
        }
    }

    // D11: reject non-token error_kind strings (spaces, punctuation, transcripts, URLs).
    for bad_kind in [
        "bad error",
        "err-hyphen",
        "secret:value",
        "https://evil.test",
        "line\nbreak",
        "مرحبا",
    ] {
        assert!(
            set_segment_status(&transcribing, SegmentStatus::Failed, Some(bad_kind)).is_none(),
            "non-token error_kind `{bad_kind}` must be rejected"
        );
    }
}

#[test]
fn pcm_ring_bounds_eviction_clear_and_d11_redacted_debug() {
    assert_eq!(PCM_CHANNELS, 1);
    assert_eq!(BLOCK_MS, 20);
    assert_eq!(BLOCK_SAMPLES, 320);
    assert_eq!(BLOCK_BYTES, 640);
    assert_eq!(MAX_PCM_RING_BYTES, 32 * 1024 * 1024);
    assert_eq!(BLOCK_QUEUE_MAX, 256);

    let default_ring = PcmRing::with_default_cap();
    assert_eq!(default_ring.write_offset(), 0);
    assert_eq!(default_ring.retained_bytes(), 0);
    assert_eq!(default_ring.dropped_bytes(), 0);
    assert!(!default_ring.overflowed());
    let default_dbg = format!("{default_ring:?}");
    assert!(default_dbg.contains("33554432"));

    let mut ring = PcmRing::new(1_000);
    ring.append(&[]);
    assert_eq!(ring.write_offset(), 0);

    for idx in 0..10_u8 {
        ring.append(&vec![idx; 500]);
    }
    assert!(ring.overflowed());
    assert_eq!(ring.dropped_bytes(), 4_000);
    assert_eq!(ring.retained_bytes(), 1_000);
    assert_eq!(ring.write_offset(), 5_000);

    // Surviving tail is [4000..5000) -> blocks 8 and 9.
    assert_eq!(ring.read_range(4_500, 5_000), vec![9_u8; 500]);
    assert_eq!(ring.read_range(4_000, 4_500), vec![8_u8; 500]);
    // Fully evicted prefix returns empty.
    assert!(ring.read_range(0, 4_000).is_empty());
    // Straddling read returns only the surviving tail [4000..4500).
    assert_eq!(ring.read_range(3_500, 4_500), vec![8_u8; 500]);
    // Empty or inverted ranges return empty.
    assert!(ring.read_range(4_500, 4_500).is_empty());
    assert!(ring.read_range(4_800, 4_500).is_empty());

    // D11: Debug never dumps retained audio bytes.
    let mut secret_ring = PcmRing::new(256);
    secret_ring.append(b"SECRET_AUDIO_SENTINEL_XYZ");
    let dbg = format!("{secret_ring:?}");
    assert!(!dbg.contains("SECRET_AUDIO_SENTINEL_XYZ"));
    assert!(!dbg.contains("83, 69, 67"));
    assert!(dbg.contains("retained_bytes: 25"));

    // clear() releases audio while keeping cumulative write_offset and dropped_bytes.
    ring.clear();
    assert_eq!(ring.retained_bytes(), 0);
    assert_eq!(ring.write_offset(), 5_000);
    assert_eq!(ring.dropped_bytes(), 4_000);
    assert!(ring.read_range(0, 5_000).is_empty());
}

#[test]
fn float_block_to_pcm16_clamps_and_zeroes_non_finite_samples() {
    assert!(float_block_to_pcm16(&[]).is_empty());
    let pcm = float_block_to_pcm16(&[
        -1.5,
        -1.0,
        0.0,
        1.0,
        1.5,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
    ]);
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    assert_eq!(samples, vec![-32_767, -32_767, 0, 32_767, 32_767, 0, 0, 0]);
}

#[test]
fn vad_segmenter_hysteresis_force_split_tail_merge_and_flush() {
    assert_eq!(VAD_SAMPLE_RATE, 16_000);
    assert_eq!(WINDOW_SAMPLES, 512);
    assert_eq!(WINDOW_BYTES, 1024);
    assert!((DEFAULT_THRESHOLD - 0.5).abs() < 1e-6);
    assert_eq!(DEFAULT_ONSET_WINDOWS, 3);
    assert_eq!(DEFAULT_PAUSE_WINDOWS, 16);
    assert!((MAX_UNIT_S - 30.0).abs() < 1e-6);
    assert!((MAX_MERGE_PAUSE_S - 2.0).abs() < 1e-6);

    // window_floats normalizes s16le samples.
    let mut raw_pair = Vec::new();
    raw_pair.extend_from_slice(&32_767_i16.to_le_bytes());
    raw_pair.extend_from_slice(&(-32_768_i16).to_le_bytes());
    raw_pair.extend_from_slice(&0_i16.to_le_bytes());
    let floats = window_floats(&raw_pair);
    assert!((floats[0] - (32_767.0 / 32_768.0)).abs() < 1e-5);
    assert!((floats[1] + 1.0).abs() < 1e-6);
    assert!(floats[2].abs() < 1e-6);

    // Below default onset (2 hits < 3) never opens a unit.
    let (mut sub_onset, spans) = feed_windows(VadConfig::default(), &[0.9, 0.9, 0.0, 0.0]);
    assert!(spans.is_empty());
    assert!(sub_onset.flush().is_none());

    // Default onset (3 hits) backdates start_byte to first hit; default pause (16 windows) closes.
    let mut default_scores = vec![0.0];
    default_scores.extend(std::iter::repeat_n(0.9, DEFAULT_ONSET_WINDOWS));
    // 15 silent windows must NOT close yet; a speech hit resets pause hysteresis.
    default_scores.extend(std::iter::repeat_n(0.0, DEFAULT_PAUSE_WINDOWS - 1));
    default_scores.push(0.9);
    default_scores.extend(std::iter::repeat_n(0.0, DEFAULT_PAUSE_WINDOWS));
    let (mut default_vad, spans) = feed_windows(VadConfig::default(), &default_scores);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].start_byte, WINDOW_BYTES);
    assert_eq!(
        spans[0].end_byte,
        (1 + DEFAULT_ONSET_WINDOWS + DEFAULT_PAUSE_WINDOWS) * WINDOW_BYTES
    );
    assert!(default_vad.flush().is_none());

    // 30 s MAX_UNIT_S force-split without any pause.
    let cap_bytes = (MAX_UNIT_S * (VAD_SAMPLE_RATE as f64) * 2.0) as usize;
    let split_index = cap_bytes.div_ceil(WINDOW_BYTES);
    let continuous_scores = vec![0.9; split_index + 4];
    let (mut split_vad, split_spans) = feed_windows(VadConfig::default(), &continuous_scores);
    assert_eq!(split_spans.len(), 1);
    assert_eq!(split_spans[0].start_byte, 0);
    assert_eq!(split_spans[0].end_byte, split_index * WINDOW_BYTES);
    assert!((split_spans[0].duration_s() - MAX_UNIT_S).abs() < 0.05);
    let tail = split_vad.flush().expect("post-split tail flushes at EOS");
    assert_eq!(tail.start_byte, split_spans[0].end_byte);
    assert_eq!(tail.end_byte, (split_index + 4) * WINDOW_BYTES);
    assert!(split_vad.flush().is_none());

    // Short unit held for tail merge under MAX_MERGE_PAUSE_S (2.0 s) when min_segment_s > 0.
    let merge_cfg = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        min_segment_s: 10.0,
        ..VadConfig::default()
    };
    let mut merge_scores = Vec::new();
    merge_scores.extend(std::iter::repeat_n(0.9, 4));
    merge_scores.extend(std::iter::repeat_n(0.0, 5)); // ~0.16s < 2.0s: held open
    merge_scores.extend(std::iter::repeat_n(0.9, 4));
    merge_scores.extend(std::iter::repeat_n(0.0, 5));
    let (mut merge_vad, merge_spans) = feed_windows(merge_cfg, &merge_scores);
    assert!(
        merge_spans.is_empty(),
        "short units under MAX_MERGE_PAUSE_S stay held for tail merge"
    );
    let merged = merge_vad.flush().expect("flush releases merged span");
    assert_eq!(merged.start_byte, 0);
    assert_eq!(merged.end_byte, 13 * WINDOW_BYTES);

    // Forced flush above MAX_MERGE_PAUSE_S (2.0 s = 64_000 bytes -> 63 windows).
    let long_pause_cfg = VadConfig {
        onset_windows: 2,
        pause_windows: 3,
        min_segment_s: 60.0,
        ..VadConfig::default()
    };
    let mut long_pause_scores = vec![0.9; 4];
    long_pause_scores.extend(std::iter::repeat_n(0.0, 63));
    let (_long_vad, long_spans) = feed_windows(long_pause_cfg, &long_pause_scores);
    assert_eq!(long_spans.len(), 1);
    assert_eq!(long_spans[0].start_byte, 0);
    assert_eq!(long_spans[0].end_byte, 4 * WINDOW_BYTES);

    // Partial block accumulation + non-finite score clamping to 0.0.
    let mut partial_vad = VadSegmenter::new(VadConfig {
        onset_windows: 1,
        pause_windows: 1,
        ..VadConfig::default()
    });
    let half = vec![0_u8; WINDOW_BYTES - 1];
    let mut calls = 0usize;
    assert!(partial_vad
        .feed(&half, &mut |_| {
            calls += 1;
            f32::NAN
        })
        .is_empty());
    assert_eq!(calls, 0);
    assert_eq!(partial_vad.bytes_fed(), WINDOW_BYTES - 1);
    assert!(partial_vad
        .feed(&[0_u8], &mut |_| {
            calls += 1;
            f32::NAN
        })
        .is_empty());
    assert_eq!(calls, 1);
    assert!(partial_vad.flush().is_none());
}

#[test]
fn session_config_redaction_inherit_dialect_model_and_literal_consent() {
    assert_eq!(dialect_for_preset("xiaomi-mimo"), "mimo-asr");
    assert_eq!(dialect_for_preset("openai"), "openai");
    assert_eq!(dialect_for_preset("custom"), "openai");
    assert_eq!(dialect_for_preset("unknown-preset"), "openai");

    assert_eq!(
        resolve_transcription_model("xiaomi-mimo", "", "mimo-v2.6-flash"),
        "mimo-v2.5-asr"
    );
    assert_eq!(
        resolve_transcription_model("xiaomi-mimo", " custom-asr ", "mimo-v2.6-flash"),
        "custom-asr"
    );
    assert_eq!(
        resolve_transcription_model("openai", "ignored", " gpt-4o-transcribe "),
        "gpt-4o-transcribe"
    );

    let mut keys = BTreeMap::new();
    keys.insert("openai".to_owned(), "sk-qa-secret-token-999".to_owned());

    // Inherit chunked_engine from provider + coerce non-bool gemini_consent to false.
    let mut view = Map::new();
    view.insert("provider".to_owned(), Value::String("openai".to_owned()));
    view.insert("chunked_engine".to_owned(), Value::String(String::new()));
    view.insert("model".to_owned(), Value::String("gpt-4o-mini".to_owned()));
    view.insert(
        "gemini_consent".to_owned(),
        Value::String("true".to_owned()),
    );
    view.insert(
        "gemini_paid_key_confirmed".to_owned(),
        Value::Number(1.into()),
    );
    let mut limits = Map::new();
    limits.insert("chat:openai.day".to_owned(), Value::Number(10.into()));
    view.insert("quota_limits".to_owned(), Value::Object(limits));

    let cfg: SessionConfig = build_session_config(&view, "sess-abc", 1_700_000_000, keys.clone());
    assert_eq!(cfg.chunked_engine, "openai");
    assert_eq!(cfg.provider_id, "openai");
    assert_eq!(cfg.provider_base_url, "https://api.openai.com/v1");
    assert_eq!(cfg.dialect, "openai");
    assert_eq!(cfg.transcription_model, "gpt-4o-mini");
    assert_eq!(cfg.post_model, "gpt-4o-mini");
    assert!(
        !cfg.gemini_enabled,
        "string/number truthiness must stay false"
    );
    assert_eq!(cfg.dictation_mode, "local");
    assert_eq!(cfg.model_size, "auto");
    assert_eq!(cfg.live_engine, "local");
    assert_eq!(cfg.cleanup_mode, "cloud");
    assert_eq!(cfg.polish_mode, "insert");

    // D11 Debug redaction hides all api_keys values.
    let debug_str = format!("{cfg:?}");
    assert!(debug_str.contains("<redacted>"));
    assert!(!debug_str.contains("sk-qa-secret-token-999"));

    // Split preset + explicit groq-whisper + literal-true consent.
    let mut mimo_view = Map::new();
    mimo_view.insert(
        "provider".to_owned(),
        Value::String("xiaomi-mimo".to_owned()),
    );
    mimo_view.insert(
        "provider_variant".to_owned(),
        Value::String("token-plan-ams".to_owned()),
    );
    mimo_view.insert(
        "chunked_engine".to_owned(),
        Value::String("groq-whisper".to_owned()),
    );
    mimo_view.insert(
        "model".to_owned(),
        Value::String("mimo-v2.6-flash".to_owned()),
    );
    mimo_view.insert("gemini_consent".to_owned(), Value::Bool(true));

    let mimo_cfg = build_session_config(&mimo_view, "sess-mimo", 42, keys);
    assert_eq!(mimo_cfg.chunked_engine, "groq-whisper");
    assert_eq!(mimo_cfg.provider_variant, "token-plan-ams");
    assert_eq!(
        mimo_cfg.provider_base_url,
        "https://token-plan-ams.xiaomimimo.com/v1"
    );
    assert_eq!(mimo_cfg.dialect, "mimo-asr");
    assert_eq!(mimo_cfg.transcription_model, "mimo-v2.5-asr");
    assert!(mimo_cfg.gemini_enabled);

    // Custom provider inherits custom when chunked_engine is blank or bogus.
    let mut custom_view = Map::new();
    custom_view.insert("provider".to_owned(), Value::String("custom".to_owned()));
    custom_view.insert(
        "provider_base_url".to_owned(),
        Value::String("https://custom.example/v1".to_owned()),
    );
    custom_view.insert(
        "chunked_engine".to_owned(),
        Value::String("unknown-junk".to_owned()),
    );
    custom_view.insert("gemini_paid_key_confirmed".to_owned(), Value::Bool(true));
    let custom_cfg = build_session_config(&custom_view, "sess-c", 0, BTreeMap::new());
    assert_eq!(custom_cfg.chunked_engine, "custom");
    assert_eq!(custom_cfg.provider_base_url, "https://custom.example/v1");
    assert!(custom_cfg.gemini_enabled);
}
