//! Phase 21 — fake-only `polish_engine` tests (`apply_polish`, `polish_last`,
//! `PolishConfig` D11 redaction). Zero OS calls, zero network sockets.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use wl_app::error::InjectionError;
use wl_app::injection::focus_guard::FocusGuard;
use wl_app::usecases::cleanup::{Stage2Error, OLLAMA_BASE_URL};
use wl_app::{
    apply_polish, paste_key_events, polish_last, ActorClock, ClipboardPort, CopyError,
    EmissionResult, ForegroundPort, InjectorPort, InputEvent, PolishApplyOptions,
    PolishClipboardSink, PolishConfig, PolishError, PolishOutcome, PresenceError,
    ProviderGatewayPort, SleeperPort, SpanRegistry, TyperActor, TyperActorDeps, WindowToken,
    INSERT_MODE, REPLACE_EXPERIMENTAL,
};
use wl_domain::gemini_gate::CONSENT_MESSAGE;
use wl_domain::retry::{AttemptFailure, ProviderReject};
use wl_domain::{EmissionKind, EmissionOut, Map, Value, SPAN_TTL_S};

const SENTINEL_KEY: &str = "sk-qa-polish-sentinel-77";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Default)]
struct FakeClip {
    content: Mutex<Option<String>>,
    pasted: Mutex<Vec<String>>,
    fail_copy: AtomicBool,
}

impl FakeClip {
    fn pasted(&self) -> Vec<String> {
        lock(&self.pasted).clone()
    }
}

impl PolishClipboardSink for FakeClip {
    fn put_and_paste_text(&mut self, text: &str) -> Result<(), InjectionError> {
        if self.fail_copy.load(Ordering::SeqCst) {
            return Err(InjectionError::ClipboardBusy);
        }
        lock(&self.pasted).push(text.to_owned());
        *lock(&self.content) = Some(text.to_owned());
        Ok(())
    }
}

impl ClipboardPort for FakeClip {
    fn read_safe(&self) -> Option<String> {
        lock(&self.content).clone()
    }

    fn copy(&self, text: &str) -> Result<(), CopyError> {
        if self.fail_copy.load(Ordering::SeqCst) {
            return Err(CopyError::Busy);
        }
        *lock(&self.content) = Some(text.to_owned());
        Ok(())
    }
}

#[derive(Default)]
struct NoopSleeper;

impl SleeperPort for NoopSleeper {
    fn sleep(&self, _duration: Duration) {}
}

struct FakeInjector {
    windows: bool,
    chunks: Mutex<Vec<Vec<InputEvent>>>,
    unicode_typed: Mutex<Vec<String>>,
    paste_keys: AtomicUsize,
}

impl FakeInjector {
    fn windows() -> Self {
        Self {
            windows: true,
            chunks: Mutex::new(Vec::new()),
            unicode_typed: Mutex::new(Vec::new()),
            paste_keys: AtomicUsize::new(0),
        }
    }

    fn chunks(&self) -> Vec<Vec<InputEvent>> {
        lock(&self.chunks).clone()
    }

    fn unicode_typed(&self) -> Vec<String> {
        lock(&self.unicode_typed).clone()
    }
}

impl InjectorPort for FakeInjector {
    fn send_input_chunk(&self, events: &[InputEvent]) -> Result<(), InjectionError> {
        lock(&self.chunks).push(events.to_vec());
        let units: Vec<u16> = events
            .iter()
            .filter(|ev| ev.virtual_key == 0 && ev.flags == wl_app::ports::KEYEVENTF_UNICODE)
            .map(|ev| ev.scan)
            .collect();
        if !units.is_empty() {
            if let Ok(text) = String::from_utf16(&units) {
                lock(&self.unicode_typed).push(text);
            }
        }
        Ok(())
    }

    fn send_paste_key(&self) -> Result<(), InjectionError> {
        self.paste_keys.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn is_windows(&self) -> bool {
        self.windows
    }
}

struct FakeForeground(AtomicI64);

impl FakeForeground {
    fn new(window: WindowToken) -> Self {
        Self(AtomicI64::new(window as i64))
    }

    fn set(&self, window: WindowToken) {
        self.0.store(window as i64, Ordering::SeqCst);
    }
}

impl ForegroundPort for FakeForeground {
    fn foreground(&self) -> Option<WindowToken> {
        let val = self.0.load(Ordering::SeqCst);
        if val <= 0 {
            None
        } else {
            Some(val as WindowToken)
        }
    }
}

#[derive(Default)]
struct FakeGateway {
    chats: Mutex<Vec<(String, Option<String>, Value)>>,
    probes: Mutex<Vec<(String, Duration)>>,
    chat_script: Mutex<VecDeque<Result<Value, AttemptFailure<ProviderReject>>>>,
    probe_script: Mutex<VecDeque<Result<(), PresenceError>>>,
}

impl FakeGateway {
    fn script_chat(&self, res: Result<Value, AttemptFailure<ProviderReject>>) {
        lock(&self.chat_script).push_back(res);
    }

    fn script_probe(&self, res: Result<(), PresenceError>) {
        lock(&self.probe_script).push_back(res);
    }

    fn chat_calls(&self) -> Vec<(String, Option<String>, Value)> {
        lock(&self.chats).clone()
    }

    fn probe_calls(&self) -> Vec<(String, Duration)> {
        lock(&self.probes).clone()
    }

    fn total_calls(&self) -> usize {
        lock(&self.chats).len() + lock(&self.probes).len()
    }
}

impl ProviderGatewayPort for FakeGateway {
    fn chat_completion(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        payload: &Value,
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        lock(&self.chats).push((
            base_url.to_owned(),
            api_key.map(str::to_owned),
            payload.clone(),
        ));
        lock(&self.chat_script)
            .pop_front()
            .expect("UNSCRIPTED chat_completion")
    }

    fn transcribe_multipart(
        &self,
        _base_url: &str,
        _api_key: Option<&str>,
        _fields: &[(&str, &str)],
        _file_part: (&str, &str, &str, &[u8]),
    ) -> Result<Value, AttemptFailure<ProviderReject>> {
        panic!("polish_engine must never call transcribe_multipart")
    }

    fn probe_presence(&self, base_url: &str, timeout: Duration) -> Result<(), PresenceError> {
        lock(&self.probes).push((base_url.to_owned(), timeout));
        lock(&self.probe_script)
            .pop_front()
            .expect("UNSCRIPTED probe_presence")
    }
}

fn chat_ok(text: &str) -> Result<Value, AttemptFailure<ProviderReject>> {
    let mut msg = Map::new();
    msg.insert("role".to_owned(), Value::String("assistant".to_owned()));
    msg.insert("content".to_owned(), Value::String(text.to_owned()));
    let mut choice = Map::new();
    choice.insert("message".to_owned(), Value::Object(msg));
    let mut root = Map::new();
    root.insert(
        "choices".to_owned(),
        Value::Array(vec![Value::Object(choice)]),
    );
    Ok(Value::Object(root))
}

struct ActorBundle {
    fg: Arc<FakeForeground>,
    clip: Arc<FakeClip>,
    inj: Arc<FakeInjector>,
    actor: TyperActor<SharedFg>,
}

struct SharedFg(Arc<FakeForeground>);

impl ForegroundPort for SharedFg {
    fn foreground(&self) -> Option<WindowToken> {
        self.0.foreground()
    }
}

fn build_actor_bundle() -> ActorBundle {
    let fg = Arc::new(FakeForeground::new(111));
    let clip = Arc::new(FakeClip::default());
    let inj = Arc::new(FakeInjector::windows());
    let sleeper: Arc<dyn SleeperPort + Send + Sync> = Arc::new(NoopSleeper);
    let registry = Arc::new(SpanRegistry::new());
    let focus_guard = FocusGuard::new(Some(SharedFg(Arc::clone(&fg))), None, None, None);
    let clock: ActorClock = Arc::new(|| 1_000);
    let deps = TyperActorDeps::new(
        focus_guard,
        clip.clone(),
        inj.clone(),
        sleeper,
        registry,
        clock,
    )
    .with_insertion_mode(REPLACE_EXPERIMENTAL);
    let actor = TyperActor::new(deps);
    ActorBundle {
        fg,
        clip,
        inj,
        actor,
    }
}

fn base_polish_config<'a>(
    cleanup_mode: &'a str,
    polish_mode: &'a str,
    provider_id: &'a str,
    provider_base_url: &'a str,
    gemini_enabled: bool,
    api_keys: &'a BTreeMap<String, String>,
) -> PolishConfig<'a> {
    PolishConfig {
        cleanup_mode,
        cleanup_model: "",
        post_model: "gpt-4o-mini",
        provider_id,
        provider_base_url,
        target_language: "",
        polish_mode,
        gemini_enabled,
        api_keys,
    }
}

#[test]
fn apply_polish_empty_text_returns_none_without_touching_clipboard_or_spans() {
    let reg = SpanRegistry::new();
    reg.record_typed(0, "kept", INSERT_MODE, 1_000);
    let mut clip = FakeClip::default();
    let mut tapped = Vec::new();
    let mut typed = Vec::new();

    let out = apply_polish(
        "",
        &reg,
        PolishApplyOptions {
            mode: REPLACE_EXPERIMENTAL,
            focus_unchanged: true,
            now_epoch: 1_005,
            on_windows: true,
        },
        |n| {
            tapped.push(n);
            Ok(())
        },
        |t| {
            typed.push(t.to_owned());
            Ok(())
        },
        &mut clip,
    )
    .expect("empty text is Ok(None)");

    assert_eq!(out, PolishOutcome::None);
    assert!(tapped.is_empty());
    assert!(typed.is_empty());
    assert!(clip.pasted().is_empty());
    assert!(
        reg.latest_valid_default(1_005).is_some(),
        "None outcome must leave valid spans intact"
    );
}

#[test]
fn apply_polish_insert_mode_pastes_and_invalidates_registry() {
    let reg = SpanRegistry::new();
    reg.record_typed(0, "prior", INSERT_MODE, 1_000);
    let mut clip = FakeClip::default();
    let mut tap_calls = 0usize;
    let mut type_calls = 0usize;

    let out = apply_polish(
        "cleaned text",
        &reg,
        PolishApplyOptions {
            mode: INSERT_MODE,
            focus_unchanged: true,
            now_epoch: 1_005,
            on_windows: true,
        },
        |_| {
            tap_calls += 1;
            Ok(())
        },
        |_| {
            type_calls += 1;
            Ok(())
        },
        &mut clip,
    )
    .expect("insert succeeds");

    assert_eq!(out, PolishOutcome::Insert);
    assert_eq!(tap_calls, 0);
    assert_eq!(type_calls, 0);
    assert_eq!(clip.pasted(), vec!["cleaned text"]);
    assert!(reg.latest_valid_default(1_005).is_none());
}

#[test]
fn apply_polish_replace_experimental_succeeds_only_with_all_proofs_and_uses_scalar_length() {
    let reg = SpanRegistry::new();
    // "مرحبا 😀": length == 7 Unicode scalars, char_count == 8 UTF-16 units.
    reg.record_typed(1, "مرحبا 😀", REPLACE_EXPERIMENTAL, 1_000);
    let mut clip = FakeClip::default();
    let mut tapped = Vec::new();
    let mut typed = Vec::new();

    let out = apply_polish(
        "polished",
        &reg,
        PolishApplyOptions {
            mode: REPLACE_EXPERIMENTAL,
            focus_unchanged: true,
            now_epoch: 1_000 + SPAN_TTL_S, // inclusive TTL boundary
            on_windows: true,
        },
        |n| {
            tapped.push(n);
            Ok(())
        },
        |t| {
            typed.push(t.to_owned());
            Ok(())
        },
        &mut clip,
    )
    .expect("replace succeeds");

    assert_eq!(out, PolishOutcome::Replace);
    assert_eq!(tapped, vec![7]);
    assert_eq!(typed, vec!["polished"]);
    assert!(clip.pasted().is_empty());
    assert!(reg.spans().iter().all(|s| !s.valid));
}

#[test]
fn apply_polish_falls_back_to_insert_on_every_doubt_and_injection_error() {
    let cases = [
        ("non-windows", true, 1_001, false, true),
        ("focus-changed", false, 1_001, true, true),
        ("expired-span", true, 1_000 + SPAN_TTL_S + 1, true, true),
        ("empty-registry", true, 1_001, true, false),
    ];

    for (label, focus_unchanged, now_epoch, on_windows, seed_span) in cases {
        let reg = SpanRegistry::new();
        if seed_span {
            reg.record_typed(0, "previous", INSERT_MODE, 1_000);
        }
        let mut clip = FakeClip::default();
        let mut tap_calls = 0usize;
        let mut type_calls = 0usize;
        let out = apply_polish(
            "safe insert",
            &reg,
            PolishApplyOptions {
                mode: REPLACE_EXPERIMENTAL,
                focus_unchanged,
                now_epoch,
                on_windows,
            },
            |_| {
                tap_calls += 1;
                Ok(())
            },
            |_| {
                type_calls += 1;
                Ok(())
            },
            &mut clip,
        )
        .expect("fallback insert succeeds");
        assert_eq!(out, PolishOutcome::Insert, "case `{label}`");
        assert_eq!(tap_calls, 0, "case `{label}` must not tap_back");
        assert_eq!(type_calls, 0, "case `{label}` must not type_text");
        assert_eq!(clip.pasted(), vec!["safe insert"], "case `{label}`");
        assert!(reg.latest_valid_default(1_001).is_none());
    }

    // tap_back error prevents type_text and falls back cleanly to Insert.
    let reg_tap = SpanRegistry::new();
    reg_tap.record_typed(0, "abc", REPLACE_EXPERIMENTAL, 1_000);
    let mut clip_tap = FakeClip::default();
    let mut type_called = false;
    let out_tap = apply_polish(
        "fallback after tap err",
        &reg_tap,
        PolishApplyOptions {
            mode: REPLACE_EXPERIMENTAL,
            focus_unchanged: true,
            now_epoch: 1_001,
            on_windows: true,
        },
        |_| Err(InjectionError::PartialInject),
        |_| {
            type_called = true;
            Ok(())
        },
        &mut clip_tap,
    )
    .expect("tap error falls back to Insert");
    assert_eq!(out_tap, PolishOutcome::Insert);
    assert!(!type_called);
    assert_eq!(clip_tap.pasted(), vec!["fallback after tap err"]);
    assert!(reg_tap.latest_valid_default(1_001).is_none());

    // type_text error falls back cleanly to Insert.
    let reg_type = SpanRegistry::new();
    reg_type.record_typed(0, "abc", REPLACE_EXPERIMENTAL, 1_000);
    let mut clip_type = FakeClip::default();
    let out_type = apply_polish(
        "fallback after type err",
        &reg_type,
        PolishApplyOptions {
            mode: REPLACE_EXPERIMENTAL,
            focus_unchanged: true,
            now_epoch: 1_001,
            on_windows: true,
        },
        |_| Ok(()),
        |_| Err(InjectionError::PartialInject),
        &mut clip_type,
    )
    .expect("type error falls back to Insert");
    assert_eq!(out_type, PolishOutcome::Insert);
    assert_eq!(clip_type.pasted(), vec!["fallback after type err"]);
    assert!(reg_type.latest_valid_default(1_001).is_none());

    // Clipboard failure propagates Err without clearing valid spans.
    let reg_clip_err = SpanRegistry::new();
    reg_clip_err.record_typed(0, "kept", INSERT_MODE, 1_000);
    let mut failing_clip = FakeClip::default();
    failing_clip.fail_copy.store(true, Ordering::SeqCst);
    let err = apply_polish(
        "blocked",
        &reg_clip_err,
        PolishApplyOptions {
            mode: INSERT_MODE,
            focus_unchanged: true,
            now_epoch: 1_001,
            on_windows: true,
        },
        |_| Ok(()),
        |_| Ok(()),
        &mut failing_clip,
    )
    .expect_err("clipboard error must surface");
    assert_eq!(err, InjectionError::ClipboardBusy);
    assert!(reg_clip_err.latest_valid_default(1_001).is_some());
}

#[test]
fn polish_last_off_skips_gateway_and_pastes_raw_text() {
    let bundle = build_actor_bundle();
    let gw = FakeGateway::default();
    let keys = BTreeMap::new();
    let cfg = base_polish_config(
        "off",
        INSERT_MODE,
        "openai",
        "https://api.openai.com/v1",
        false,
        &keys,
    );

    let out = polish_last("raw phrase", &bundle.actor, &gw, &cfg, 1_001, true)
        .expect("cleanup off succeeds");
    assert_eq!(out, PolishOutcome::Insert);
    assert_eq!(gw.total_calls(), 0);
    assert_eq!(bundle.clip.read_safe().as_deref(), Some("raw phrase"));
    assert_eq!(bundle.inj.chunks(), vec![paste_key_events()]);
}

#[test]
fn polish_last_local_ollama_probes_first_never_falls_back_to_cloud_and_uses_cleanup_model() {
    let bundle = build_actor_bundle();
    let gw_down = FakeGateway::default();
    gw_down.script_probe(Err(PresenceError));
    let mut keys = BTreeMap::new();
    keys.insert("openai".to_owned(), SENTINEL_KEY.to_owned());
    let cfg = base_polish_config(
        "local-ollama",
        INSERT_MODE,
        "openai",
        "https://api.openai.com/v1",
        false,
        &keys,
    );

    let err = polish_last(
        "secret raw speech",
        &bundle.actor,
        &gw_down,
        &cfg,
        1_001,
        true,
    )
    .expect_err("absent Ollama must fail closed");
    assert_eq!(err, PolishError::Stage2(Stage2Error::PresenceUnreachable));
    assert_eq!(gw_down.probe_calls().len(), 1);
    assert_eq!(gw_down.probe_calls()[0].0, OLLAMA_BASE_URL);
    assert!(
        gw_down.chat_calls().is_empty(),
        "absent Ollama must NEVER fall back to cloud chat"
    );
    assert!(bundle.clip.read_safe().is_none());
    assert!(bundle.inj.chunks().is_empty());

    // Present Ollama uses cleanup_model override with keyless request.
    let gw_up = FakeGateway::default();
    gw_up.script_probe(Ok(()));
    gw_up.script_chat(chat_ok("ollama polished"));
    let mut cfg_override = cfg;
    cfg_override.cleanup_model = "qwen2.5:3b";
    let out = polish_last("raw", &bundle.actor, &gw_up, &cfg_override, 1_001, true)
        .expect("present Ollama succeeds");
    assert_eq!(out, PolishOutcome::Insert);
    let chats = gw_up.chat_calls();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].0, OLLAMA_BASE_URL);
    assert_eq!(chats[0].1, None);
    assert_eq!(chats[0].2["model"], Value::String("qwen2.5:3b".to_owned()));
    assert_eq!(bundle.clip.read_safe().as_deref(), Some("ollama polished"));
}

#[test]
fn polish_last_cloud_enforces_gemini_consent_before_gateway_and_never_falls_back_on_error() {
    let bundle = build_actor_bundle();
    let gw = FakeGateway::default();
    let mut keys = BTreeMap::new();
    keys.insert("google-gemini".to_owned(), SENTINEL_KEY.to_owned());
    keys.insert("custom".to_owned(), SENTINEL_KEY.to_owned());

    // 1) Gemini preset without consent fails BEFORE any gateway call.
    let cfg_preset = base_polish_config(
        "cloud",
        INSERT_MODE,
        "google-gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        false,
        &keys,
    );
    let err_preset = polish_last("secret raw", &bundle.actor, &gw, &cfg_preset, 1_001, true)
        .expect_err("Gemini without consent must fail closed");
    assert_eq!(
        err_preset,
        PolishError::Stage2(Stage2Error::ConsentRequired)
    );
    assert_eq!(err_preset.to_string(), CONSENT_MESSAGE);
    assert_eq!(gw.total_calls(), 0);

    // 2) Custom URL pointing at Gemini host without consent also fails BEFORE any call.
    let cfg_custom = base_polish_config(
        "cloud",
        INSERT_MODE,
        "custom",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        false,
        &keys,
    );
    let err_custom = polish_last("secret raw", &bundle.actor, &gw, &cfg_custom, 1_001, true)
        .expect_err("Custom Gemini host without consent must fail closed");
    assert_eq!(
        err_custom,
        PolishError::Stage2(Stage2Error::ConsentRequired)
    );
    assert_eq!(gw.total_calls(), 0);

    // 3) Stage-2 transport error propagates untouched and NEVER types raw transcript.
    let mut cfg_ok = cfg_preset;
    cfg_ok.gemini_enabled = true;
    gw.script_chat(Err(AttemptFailure::Transport(ProviderReject::Timeout)));
    let stage2_err = polish_last("secret raw", &bundle.actor, &gw, &cfg_ok, 1_001, true)
        .expect_err("stage-2 error must propagate");
    assert_eq!(
        stage2_err,
        PolishError::Stage2(Stage2Error::Transport(AttemptFailure::Transport(
            ProviderReject::Timeout
        )))
    );
    let rendered = stage2_err.to_string();
    assert!(!rendered.contains("secret raw"));
    assert!(!rendered.contains(SENTINEL_KEY));
    assert!(bundle.clip.read_safe().is_none());
    assert!(bundle.inj.chunks().is_empty());

    // 4) Success with valid span on Windows triggers replace-experimental via TyperActor.
    assert_eq!(
        bundle.actor.guarded_emit(EmissionOut {
            text: "old".to_owned(),
            segment_seq: 0,
            emission_seq: 0,
            kind: EmissionKind::Phrase,
            replaces_seq: -1,
            is_final: true,
            words: Vec::new(),
        }),
        Ok(EmissionResult::Typed)
    );
    bundle.fg.set(111); // ensure unchanged focus
    gw.script_chat(chat_ok("new"));
    let mut cfg_replace = cfg_ok;
    cfg_replace.polish_mode = REPLACE_EXPERIMENTAL;
    let outcome = polish_last("old", &bundle.actor, &gw, &cfg_replace, 1_005, true)
        .expect("cloud polish replace succeeds");
    assert_eq!(outcome, PolishOutcome::Replace);
    assert!(bundle.inj.unicode_typed().contains(&"new".to_owned()));
    assert!(bundle
        .actor
        .registry()
        .latest_valid_default(1_005)
        .is_none());

    // D11 Debug redaction on PolishConfig.
    let dbg = format!("{cfg_replace:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains(SENTINEL_KEY));
}
