//! Phase 20 — pure polish-span registry and emission-gate tests (plan
//! rust-rewrite-phase19-20), mirroring `test_dictation_types.py` L225-314.
//!
//! QA-owned, test-only: edits no production source and performs zero I/O or
//! clock reads.

use wl_domain::{
    invalidate_spans, latest_valid_span, next_seq, register_span, validate_emission, EmissionKind,
    EmissionOut, PolishSpan, TypedSpan, SPAN_REGISTRY_CAPACITY, SPAN_TTL_S,
};

fn make_span(span_id: u64, emission_seq: i64, created_at_epoch: i64, valid: bool) -> TypedSpan {
    TypedSpan {
        span_id,
        emission_seq,
        char_count: 10,
        word_count: 2,
        start: 0,
        length: 5,
        insertion_mode: "insert".to_owned(),
        created_at_epoch,
        valid,
    }
}

#[test]
fn constants_and_polish_span_alias_match_python_contract() {
    assert_eq!(SPAN_REGISTRY_CAPACITY, 4);
    assert_eq!(SPAN_TTL_S, 600);
    let span = make_span(1, 0, 1_000, true);
    let alias: PolishSpan = span.clone();
    assert_eq!(alias, span);
}

#[test]
fn register_span_is_newest_first_invalidates_older_and_drops_oldest_beyond_capacity() {
    let s1 = make_span(1, 0, 1_000, true);
    let s2 = make_span(2, 1, 1_001, true);

    let reg1 = register_span(&[], s1);
    assert_eq!(reg1.len(), 1);
    assert!(reg1[0].valid);

    let reg2 = register_span(&reg1, s2);
    // Input slice was untouched (pure).
    assert!(reg1[0].valid);
    assert_eq!(
        reg2.iter().map(|s| s.span_id).collect::<Vec<_>>(),
        vec![2, 1],
        "registry must be ordered newest-first"
    );
    assert!(reg2[0].valid, "newest span remains valid");
    assert!(
        !reg2[1].valid,
        "registering a newer span must invalidate every earlier span"
    );

    // Fill past capacity (4) with 6 spans: newest 4 survive [6, 5, 4, 3].
    let mut reg = Vec::new();
    for id in 1..=6_u64 {
        reg = register_span(
            &reg,
            make_span(id, (id - 1) as i64, 1_000 + id as i64, true),
        );
    }
    assert_eq!(reg.len(), SPAN_REGISTRY_CAPACITY);
    assert_eq!(
        reg.iter().map(|s| s.span_id).collect::<Vec<_>>(),
        vec![6, 5, 4, 3],
        "capacity 4 must keep newest and drop oldest"
    );
    assert_eq!(
        reg.iter().map(|s| s.valid).collect::<Vec<_>>(),
        vec![true, false, false, false]
    );
}

#[test]
fn invalidate_spans_supports_by_id_all_and_none_purely() {
    let mixed = vec![
        make_span(3, 2, 1_002, true),
        make_span(2, 1, 1_001, true),
        make_span(1, 0, 1_000, false),
    ];

    // No selector: returns unchanged clone.
    let unchanged = invalidate_spans(&mixed, None, false);
    assert_eq!(unchanged, mixed);

    // Non-matching id: returns unchanged clone.
    let missing_id = invalidate_spans(&mixed, Some(999), false);
    assert_eq!(missing_id, mixed);

    // By id: clears only matching span.
    let cleared_one = invalidate_spans(&mixed, Some(2), false);
    assert!(cleared_one[0].valid);
    assert!(!cleared_one[1].valid);
    assert!(!cleared_one[2].valid);
    assert!(mixed[1].valid, "source slice must remain untouched");

    // All: clears every span.
    let cleared_all = invalidate_spans(&mixed, None, true);
    assert!(cleared_all.iter().all(|s| !s.valid));
    assert!(mixed[0].valid, "source slice must remain untouched");
}

#[test]
fn latest_valid_span_enforces_inclusive_ttl_validity_and_newest_first() {
    let reg = register_span(&[], make_span(1, 0, 1_000, true));

    // Within TTL and exact inclusive upper boundary (now - created == ttl_s).
    assert_eq!(latest_valid_span(&reg, 1_000, SPAN_TTL_S), Some(&reg[0]));
    assert_eq!(
        latest_valid_span(&reg, 1_000 + SPAN_TTL_S, SPAN_TTL_S),
        Some(&reg[0]),
        "TTL upper bound <= ttl_s must be inclusive"
    );

    // One second past TTL returns None.
    assert_eq!(
        latest_valid_span(&reg, 1_000 + SPAN_TTL_S + 1, SPAN_TTL_S),
        None,
        "expired span must return None"
    );

    // Invalidated span returns None even within TTL.
    let invalidated = invalidate_spans(&reg, None, true);
    assert_eq!(latest_valid_span(&invalidated, 1_000, SPAN_TTL_S), None);

    // Empty registry returns None.
    assert_eq!(latest_valid_span(&[], 1_000, SPAN_TTL_S), None);

    // Mixed validity chooses newest valid span.
    let mixed = vec![
        make_span(3, 2, 1_002, false),
        make_span(2, 1, 1_001, true),
        make_span(1, 0, 1_000, true),
    ];
    assert_eq!(
        latest_valid_span(&mixed, 1_100, SPAN_TTL_S).map(|s| s.span_id),
        Some(2)
    );

    // Saturating age subtraction handles extreme epochs without overflow panic.
    let ancient = vec![make_span(1, 0, i64::MIN, true)];
    assert_eq!(latest_valid_span(&ancient, i64::MAX, SPAN_TTL_S), None);
    let future_created = vec![make_span(1, 0, 1_000, true)];
    assert_eq!(
        latest_valid_span(&future_created, 900, SPAN_TTL_S).map(|s| s.span_id),
        Some(1)
    );
}

#[test]
fn next_seq_is_zero_based_clamps_below_minus_one_and_monotonic() {
    assert_eq!(next_seq(-1), 0);
    assert_eq!(next_seq(-2), 0);
    assert_eq!(next_seq(i64::MIN), 0);
    assert_eq!(next_seq(0), 1);
    assert_eq!(next_seq(41), 42);
    assert_eq!(next_seq(i64::MAX), i64::MAX);

    let mut seq = -1;
    let mut sequence = Vec::new();
    for _ in 0..5 {
        seq = next_seq(seq);
        sequence.push(seq);
    }
    assert_eq!(sequence, vec![0, 1, 2, 3, 4]);
}

#[test]
fn validate_emission_allows_phrase_and_polish_insert_and_gates_correction() {
    let reg = register_span(&[], make_span(1, 7, 1_000, true));

    let phrase = EmissionOut {
        text: "hello".to_owned(),
        kind: EmissionKind::Phrase,
        ..EmissionOut::default()
    };
    let polish_insert = EmissionOut {
        text: "polished".to_owned(),
        kind: EmissionKind::PolishInsert,
        ..EmissionOut::default()
    };
    let valid_correction = EmissionOut {
        text: "corrected".to_owned(),
        kind: EmissionKind::Correction,
        replaces_seq: 7,
        ..EmissionOut::default()
    };
    let dangling_correction = EmissionOut {
        text: "dangling".to_owned(),
        kind: EmissionKind::Correction,
        replaces_seq: 99,
        ..EmissionOut::default()
    };

    assert!(validate_emission(&phrase, &[]));
    assert!(validate_emission(&polish_insert, &[]));
    assert!(validate_emission(&phrase, &reg));
    assert!(validate_emission(&polish_insert, &reg));
    assert!(validate_emission(&valid_correction, &reg));
    assert!(
        !validate_emission(&dangling_correction, &reg),
        "Correction with unmatched replaces_seq must be rejected"
    );
    assert!(
        !validate_emission(&valid_correction, &[]),
        "Correction against empty registry must be rejected"
    );

    let invalidated = invalidate_spans(&reg, None, true);
    assert!(
        !validate_emission(&valid_correction, &invalidated),
        "Correction against invalidated span must be rejected"
    );
}

#[test]
fn typed_span_structurally_contains_no_transcript_text_field_d11() {
    let span = make_span(1, 7, 1_000, true);
    // Exhaustive destructuring pins at compile time that TypedSpan holds only
    // structural counts/epochs/mode and zero transcript text field.
    let TypedSpan {
        span_id,
        emission_seq,
        char_count,
        word_count,
        start,
        length,
        insertion_mode,
        created_at_epoch,
        valid,
    } = span.clone();

    assert_eq!(span_id, 1);
    assert_eq!(emission_seq, 7);
    assert_eq!(char_count, 10);
    assert_eq!(word_count, 2);
    assert_eq!(start, 0);
    assert_eq!(length, 5);
    assert_eq!(insertion_mode, "insert");
    assert_eq!(created_at_epoch, 1_000);
    assert!(valid);

    let debug = format!("{span:?}");
    assert!(
        !debug.contains("text:"),
        "TypedSpan Debug must contain no text field: {debug}"
    );
}
