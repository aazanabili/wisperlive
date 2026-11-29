//! Dynamic-loaded ONNX Runtime execution helper for Silero VAD v5 (`--features silero-vad`).
//!
//! Implements Silero v5's 16 kHz streaming contract (`[1, 576]` = 64-sample tail
//! context + 512-sample frame, `[2, 1, 128]` recurrent `state` -> `stateN`, and
//! 0-D `int64` `sr = 16000`). Uses dynamic loading (`load-dynamic`), CPU-only
//! single-threaded execution, zero `unsafe`/`unwrap`/`expect`/`panic!`.

use std::path::Path;
use std::sync::Mutex;

use ort::session::Session;
use ort::value::Tensor;

use crate::vad::{VadError, VAD_WINDOW_SAMPLES};

const CONTEXT_SAMPLES: usize = 64;
const STATE_LEN: usize = 2 * 128;
const INPUT_LEN: usize = CONTEXT_SAMPLES + VAD_WINDOW_SAMPLES;
const SAMPLE_RATE_I64: i64 = 16_000;

static ORT_INITIALIZED: Mutex<bool> = Mutex::new(false);

pub(crate) struct SileroBackend {
    session: Session,
    state: Vec<f32>,
    context: [f32; CONTEXT_SAMPLES],
}

fn ensure_ort_initialized(dylib_path: Option<&Path>) -> Result<(), VadError> {
    let mut initialized = match ORT_INITIALIZED.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if *initialized {
        return Ok(());
    }
    match dylib_path {
        Some(path) => {
            if path.as_os_str().is_empty() || !path.is_file() {
                return Err(VadError::RuntimeLoadFailed);
            }
            let builder = ort::init_from(path).map_err(|_| VadError::RuntimeLoadFailed)?;
            let _ = builder.commit();
        }
        None => {
            let _ = ort::init().commit();
        }
    }
    *initialized = true;
    Ok(())
}

fn validate_silero_v5_graph(session: &Session) -> Result<(), VadError> {
    let inputs = session.inputs();
    let has_input = inputs.iter().any(|item| item.name() == "input");
    let has_state = inputs.iter().any(|item| item.name() == "state");
    let has_sr = inputs.iter().any(|item| item.name() == "sr");
    let outputs = session.outputs();
    if !(has_input && has_state && has_sr && outputs.len() >= 2) {
        return Err(VadError::InferenceFailed);
    }
    Ok(())
}

pub(crate) fn load_silero_backend(
    model_path: &Path,
    dylib_path: Option<&Path>,
) -> Result<SileroBackend, VadError> {
    if model_path.as_os_str().is_empty() || !model_path.is_file() {
        return Err(VadError::ModelMissing);
    }
    ensure_ort_initialized(dylib_path)?;
    let builder = Session::builder().map_err(|_| VadError::RuntimeLoadFailed)?;
    let builder = builder
        .with_intra_threads(1)
        .map_err(|_| VadError::RuntimeLoadFailed)?;
    let mut builder = builder
        .with_inter_threads(1)
        .map_err(|_| VadError::RuntimeLoadFailed)?;
    let session = builder
        .commit_from_file(model_path)
        .map_err(|_| VadError::InferenceFailed)?;
    validate_silero_v5_graph(&session)?;
    Ok(SileroBackend {
        session,
        state: vec![0.0_f32; STATE_LEN],
        context: [0.0_f32; CONTEXT_SAMPLES],
    })
}

impl SileroBackend {
    pub(crate) fn reset_state(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }

    pub(crate) fn score_window(&mut self, samples_512: &[f32]) -> Result<f32, VadError> {
        if samples_512.len() != VAD_WINDOW_SAMPLES {
            return Ok(0.0);
        }
        let mut input_buf = Vec::with_capacity(INPUT_LEN);
        input_buf.extend_from_slice(&self.context);
        input_buf.extend_from_slice(samples_512);

        let x = Tensor::from_array(([1_usize, INPUT_LEN], input_buf))
            .map_err(|_| VadError::InferenceFailed)?;
        let st = Tensor::from_array(([2_usize, 1, 128], self.state.clone()))
            .map_err(|_| VadError::InferenceFailed)?;
        let sr = Tensor::from_array(([] as [usize; 0], vec![SAMPLE_RATE_I64]))
            .map_err(|_| VadError::InferenceFailed)?;

        let outputs = self
            .session
            .run(ort::inputs!["input" => x, "state" => st, "sr" => sr])
            .map_err(|_| VadError::InferenceFailed)?;

        let (_, prob_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| VadError::InferenceFailed)?;
        let (_, next_state) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|_| VadError::InferenceFailed)?;
        let Some(next_slice) = next_state.get(..STATE_LEN) else {
            return Err(VadError::InferenceFailed);
        };
        let Some(tail_ctx) = samples_512.get(VAD_WINDOW_SAMPLES - CONTEXT_SAMPLES..) else {
            return Err(VadError::InferenceFailed);
        };
        self.state.copy_from_slice(next_slice);
        self.context.copy_from_slice(tail_ctx);
        Ok(prob_slice.first().copied().unwrap_or(0.0))
    }
}
