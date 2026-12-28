use nobodywho::worker::AsyncWorker;
use pyo3::exceptions::PyKeyboardInterrupt;
use pyo3::prelude::*;
use pyo3::{PyTypeInfo, type_hint_union};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nobodywho::render_miette;

mod parse;

/// Any core error as a `RuntimeError`, rendered with its diagnostic help text.
fn err(e: impl nobodywho::miette::Diagnostic) -> PyErr {
    pyo3::exceptions::PyRuntimeError::new_err(render_miette(&e))
}

/// `None` keeps whatever the chat already has.
fn py_completion_options(
    sampler: Option<SamplerConfig>,
    template_variables: Option<HashMap<String, bool>>,
    tools: Option<Vec<Tool>>,
) -> nobodywho::chat::Options {
    nobodywho::chat::Options {
        sampler: sampler.map(|s| s.sampler_config),
        template_variables,
        tools: tools.map(|tools| tools.into_iter().map(|t| t.tool).collect()),
    }
}

fn compatible_completion_options(
    temperature: Option<f32>,
    top_p: Option<f32>,
    seed: Option<u32>,
) -> PyResult<nobodywho::chat::Options> {
    let sampler =
        nobodywho::sampler::SamplerConfig::from_openai_parameters(temperature, top_p, seed)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
    Ok(nobodywho::chat::Options::new().with_sampler(sampler))
}

fn validate_output_limit(
    chat: &nobodywho::chat::ChatHandle,
    max_tokens: Option<usize>,
    py: Python<'_>,
) -> PyResult<Option<usize>> {
    let Some(max_tokens) = max_tokens else {
        return Ok(None);
    };
    let context_size = py
        .detach(|| chat.get_stats())
        .map_err(|error| pyo3::exceptions::PyRuntimeError::new_err(error.to_string()))?
        .context_size as usize;
    if max_tokens == 0 || max_tokens > context_size {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "the output token limit must be between 1 and {context_size}"
        )));
    }
    Ok(Some(max_tokens))
}

/// Gate for forwarding tracing events to Python's logging module.
/// Set to `true` after pyo3_log is installed, set to `false` via an `atexit`
/// handler before `Py_FinalizeEx` runs. This prevents worker threads from
/// calling into a partially-destroyed interpreter during shutdown.
static PYTHON_LOGGING_AVAILABLE: AtomicBool = AtomicBool::new(false);

/// `Model` objects contain a GGUF model. It is primarily useful for sharing a single model instance
/// between multiple `Chat`, `Encoder`, `CrossEncoder`, or `Decision` instances.
/// Sharing is efficient because the underlying model data is reference-counted.
/// There is no `ModelAsync` variant. A regular `Model` can be used with both `Chat` and `ChatAsync`.
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Model {
    model: Arc<nobodywho::llm::Model>,
}

struct PythonDownloadContext {
    cancelled: Arc<AtomicBool>,
    signal_error: Arc<Mutex<Option<PyErr>>>,
}

impl PythonDownloadContext {
    fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            signal_error: Arc::new(Mutex::new(None)),
        }
    }

    fn cancellation_callback(&self) -> nobodywho::llm::DownloadCancellationCallback {
        let cancelled = Arc::clone(&self.cancelled);
        let signal_error = Arc::clone(&self.signal_error);
        Arc::new(move || {
            if cancelled.load(Ordering::Relaxed) {
                return true;
            }
            Python::attach(|py| match py.check_signals() {
                Ok(()) => false,
                Err(error) => {
                    *signal_error.lock().expect("signal error mutex poisoned") = Some(error);
                    cancelled.store(true, Ordering::Relaxed);
                    true
                }
            })
        })
    }

    fn finish<T>(&self, result: Result<T, nobodywho::errors::LoadModelError>) -> PyResult<T> {
        if let Some(error) = self
            .signal_error
            .lock()
            .expect("signal error mutex poisoned")
            .take()
        {
            return Err(error);
        }
        Python::attach(|py| py.check_signals())?;
        result.map_err(err)
    }

    fn resolve_progress(
        &self,
        py_callback: Option<Py<PyAny>>,
    ) -> PyResult<Option<nobodywho::llm::DownloadProgressCallback>> {
        let Some(callback) = py_callback else {
            return Ok(None);
        };
        Python::attach(|py| {
            if !callback.bind(py).is_callable() {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "on_download_progress must be callable, taking (downloaded_bytes, total_bytes)",
                ));
            }
            Ok(())
        })?;

        let cancelled = Arc::clone(&self.cancelled);
        let signal_error = Arc::clone(&self.signal_error);
        Ok(Some(Arc::new(move |downloaded: u64, total: u64| {
            Python::attach(|py| {
                if let Err(error) = callback.call1(py, (downloaded, total)) {
                    if error.is_instance_of::<PyKeyboardInterrupt>(py) {
                        *signal_error.lock().expect("signal error mutex poisoned") = Some(error);
                        cancelled.store(true, Ordering::Relaxed);
                    } else {
                        error.print(py);
                    }
                }
            });
        }) as nobodywho::llm::DownloadProgressCallback))
    }
}

fn resolve_on_download_progress(
    py_callback: Option<Py<PyAny>>,
) -> PyResult<Option<nobodywho::llm::DownloadProgressCallback>> {
    let Some(callback) = py_callback else {
        return Ok(None);
    };
    Python::attach(|py| {
        if !callback.bind(py).is_callable() {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "on_download_progress must be callable, taking (downloaded_bytes, total_bytes)",
            ));
        }
        Ok(())
    })?;
    Ok(Some(Arc::new(move |downloaded: u64, total: u64| {
        Python::attach(|py| {
            if let Err(error) = callback.call1(py, (downloaded, total)) {
                error.print(py);
            }
        });
    }) as nobodywho::llm::DownloadProgressCallback))
}

impl Model {
    fn load(
        model_path: &str,
        use_gpu_if_available: bool,
        mmproj_path: Option<&str>,
        draft_path: Option<&str>,
        on_download_progress: Option<Py<PyAny>>,
        fit: nobodywho::memory::OffloadFit,
    ) -> PyResult<Self> {
        let download = PythonDownloadContext::new();
        let progress = download.resolve_progress(on_download_progress)?;
        let model = download.finish(nobodywho::llm::get_model_fitted(
            model_path,
            use_gpu_if_available,
            mmproj_path,
            draft_path,
            progress,
            Some(download.cancellation_callback()),
            fit,
        ))?;
        Ok(Self {
            model: Arc::new(model),
        })
    }
}

#[pymethods]
impl Model {
    /// Create a new Model from a GGUF file.
    ///
    /// Args:
    ///     model_path: Local path, `huggingface:` path, `https://` URL, or `auto` for memory-based model selection. Remote models are downloaded and cached automatically.
    ///     use_gpu_if_available: If True, attempts to use GPU acceleration. Defaults to True.
    ///     projection_model_path: Path or URL to a multimodal projector file for vision models. Accepts the same formats as model_path. Defaults to None.
    ///     draft_model_path: Path or URL to a compatible MTP draft-heads gguf (e.g. `mtp-gemma-4-E2B-it.gguf` for Gemma-4-E2B). Loading it lets subsequent Chats opt into MTP speculative decoding via `mtp=MtpConfig()` on `Chat(...)`. Adds around 5% to VRAM usage. For models that bundle MTP layers (e.g. Qwen3.5), pass the model file itself; it is only loaded once. Defaults to None.
    ///     on_download_progress: Optional callable invoked during model downloads with `(downloaded_bytes, total_bytes)`. Not called for locally cached models. If a projection model is also downloaded, the callback fires for each download sequentially, so `total_bytes` resets between them. Defaults to None.
    ///
    /// Returns:
    ///     A Model instance
    ///
    /// Raises:
    ///     RuntimeError: If the model file cannot be loaded
    #[new]
    #[pyo3(signature = (model_path: "os.PathLike | str", use_gpu_if_available = true, projection_model_path: "os.PathLike | str | None" = None, draft_model_path: "os.PathLike | str | None" = None, on_download_progress: "typing.Callable[[int, int], None] | None" = None) -> "Model")]
    pub fn new(
        model_path: std::path::PathBuf,
        use_gpu_if_available: bool,
        projection_model_path: Option<std::path::PathBuf>,
        draft_model_path: Option<std::path::PathBuf>,
        on_download_progress: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let path_str = model_path.to_str().ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "Path contains invalid UTF-8: {}",
                model_path.display()
            ))
        })?;
        let mmproj_str = projection_model_path
            .as_ref()
            .map(|p| {
                p.to_str().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(format!(
                        "Path contains invalid UTF-8: {}",
                        p.display()
                    ))
                })
            })
            .transpose()?;
        let draft_str = draft_model_path
            .as_ref()
            .map(|p| {
                p.to_str().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(format!(
                        "Path contains invalid UTF-8: {}",
                        p.display()
                    ))
                })
            })
            .transpose()?;
        Self::load(
            path_str,
            use_gpu_if_available,
            mmproj_str,
            draft_str,
            on_download_progress,
            Default::default(),
        )
    }

    /// Asynchronously load a model from a GGUF file.
    ///
    /// This static method loads a model asynchronously, which is useful for loading large models
    /// without blocking the async event loop. The blocking model load operation is offloaded to
    /// a background thread, allowing other async tasks to continue running.
    ///
    /// Args:
    ///     model_path: Local path, `huggingface:` path, `https://` URL, or `auto` for memory-based model selection. Remote models are downloaded and cached automatically.
    ///     use_gpu_if_available: If True, attempts to use GPU acceleration. Defaults to True.
    ///     projection_model_path: Path or URL to a multimodal projector file for vision models. Accepts the same formats as model_path. Defaults to None.
    ///     draft_model_path: Path or URL to a compatible MTP draft-heads gguf. See `Model.__init__` for details. Defaults to None.
    ///     on_download_progress: Optional callable invoked during model downloads with `(downloaded_bytes, total_bytes)`. Not called for locally cached models. If a projection model is also downloaded, the callback fires for each download sequentially, so `total_bytes` resets between them. Defaults to None.
    ///
    /// Returns:
    ///     A Model instance wrapped in an awaitable (async function returns a coroutine)
    ///
    /// Raises:
    ///     RuntimeError: If the model file cannot be loaded
    #[staticmethod]
    #[pyo3(signature = (model_path: "os.PathLike | str", use_gpu_if_available = true, projection_model_path: "os.PathLike | str | None" = None, draft_model_path: "os.PathLike | str | None" = None, on_download_progress: "typing.Callable[[int, int], None] | None" = None) -> "Model")]
    pub async fn load_model_async(
        model_path: std::path::PathBuf,
        use_gpu_if_available: bool,
        projection_model_path: Option<std::path::PathBuf>,
        draft_model_path: Option<std::path::PathBuf>,
        on_download_progress: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let path_str = model_path
            .to_str()
            .ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "Path contains invalid UTF-8: {}",
                    model_path.display()
                ))
            })?
            .to_owned();
        let mmproj_str = projection_model_path
            .as_ref()
            .map(|p| {
                p.to_str().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(format!(
                        "Path contains invalid UTF-8: {}",
                        p.display()
                    ))
                })
            })
            .transpose()?
            .map(str::to_owned);
        let draft_str = draft_model_path
            .as_ref()
            .map(|p| {
                p.to_str().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(format!(
                        "Path contains invalid UTF-8: {}",
                        p.display()
                    ))
                })
            })
            .transpose()?
            .map(str::to_owned);
        let progress = resolve_on_download_progress(on_download_progress)?;
        let worker = AsyncWorker::new();
        let model_result = worker
            .run(move || {
                nobodywho::llm::get_model(
                    &path_str,
                    use_gpu_if_available,
                    mmproj_str.as_deref(),
                    draft_str.as_deref(),
                    progress,
                )
            })
            .await;
        match model_result {
            Ok(model) => Ok(Self {
                model: Arc::new(model),
            }),
            Err(e) => Err(err(e)),
        }
    }

    /// The identifier used to load this model.
    #[getter]
    pub fn source(&self) -> String {
        self.model.source().to_string()
    }

    /// The maximum context size this model was trained with.
    #[getter]
    pub fn max_ctx(&self) -> u32 {
        self.model.max_ctx()
    }
}

/// This type represents a `Model | str` from python
/// The intent is to allow passing a string path directly to constructors like Chat
/// to make the simplest possible usage of nobodywho even simpler
/// i.e. `Chat("./model.gguf")` instead of `Chat(Model("./model.gguf"))`
#[derive(FromPyObject)]
pub enum ModelOrPath {
    ModelObj(Model),
    Path(std::path::PathBuf),
}

impl ModelOrPath {
    fn source(&self) -> PyResult<String> {
        match self {
            Self::ModelObj(model) => Ok(model.model.source().to_string()),
            Self::Path(path) => path.to_str().map(str::to_owned).ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "Path contains invalid UTF-8: {}",
                    path.display()
                ))
            }),
        }
    }

    /// returns nobodywho core's internal model struct from a python `str | Model`
    fn get_inner_model(&self) -> PyResult<Arc<nobodywho::llm::Model>> {
        match self {
            Self::ModelObj(model_obj) => Ok(Arc::clone(&model_obj.model)),
            // default to (trying to) use GPU if a string is passed
            Self::Path(path) => {
                let path_str = path.to_str().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(format!(
                        "Path contains invalid UTF-8: {}",
                        path.display()
                    ))
                })?;
                let download = PythonDownloadContext::new();
                download
                    .finish(nobodywho::llm::get_model_cancellable(
                        path_str,
                        true,
                        None,
                        None,
                        None,
                        Some(download.cancellation_callback()),
                    ))
                    .map(Arc::new)
            }
        }
    }
}

#[derive(Default)]
struct NobodyWhoState {
    cached_model: Mutex<Option<Arc<nobodywho::llm::Model>>>,
}

impl NobodyWhoState {
    fn model_for(
        &self,
        requested: ModelOrPath,
        py: Python<'_>,
    ) -> PyResult<(Arc<nobodywho::llm::Model>, String)> {
        let requested_source = requested.source()?;
        let supplied_model = match requested {
            ModelOrPath::ModelObj(model) => Some(Arc::clone(&model.model)),
            ModelOrPath::Path(_) => None,
        };
        let model = py
            .detach(|| -> Result<Arc<nobodywho::llm::Model>, String> {
                let mut cached = self
                    .cached_model
                    .lock()
                    .map_err(|_| "NobodyWho model cache is unavailable".to_string())?;
                if let Some(model) = supplied_model.as_ref() {
                    *cached = Some(Arc::clone(model));
                    return Ok(Arc::clone(model));
                }
                if let Some(model) = cached
                    .as_ref()
                    .filter(|cached| cached.source() == requested_source)
                    .map(Arc::clone)
                {
                    return Ok(model);
                }
                let model = nobodywho::llm::get_model(&requested_source, true, None, None, None)
                    .map(Arc::new)
                    .map_err(|error| render_miette(&error))?;
                *cached = Some(Arc::clone(&model));
                Ok(model)
            })
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)?;
        let source = model.source().to_string();
        Ok((model, source))
    }
}

struct RequestOptions {
    temperature: Option<f32>,
    top_p: Option<f32>,
    seed: Option<u32>,
    template_variables: HashMap<String, bool>,
    tools: Vec<Tool>,
    thinking: Option<bool>,
    max_tokens: Option<usize>,
    n_ctx: u32,
    n_threads: Option<u32>,
    mtp: Option<MtpConfig>,
}

struct CompletionRequest {
    model: ModelOrPath,
    messages: Vec<nobodywho::chat::Message>,
    options: RequestOptions,
    id_prefix: &'static str,
}

fn request_completion_stream(
    model: Arc<nobodywho::llm::Model>,
    messages: Vec<nobodywho::chat::Message>,
    options: RequestOptions,
    py: Python<'_>,
) -> PyResult<nobodywho::chat::CompletionStream> {
    let RequestOptions {
        temperature,
        top_p,
        seed,
        mut template_variables,
        tools,
        thinking,
        max_tokens,
        n_ctx,
        n_threads,
        mtp,
    } = options;
    let completion_options = compatible_completion_options(temperature, top_p, seed)?;
    if let Some(thinking) = thinking {
        template_variables.insert("enable_thinking".to_string(), thinking);
    }
    let mut builder = nobodywho::chat::ChatBuilder::new(model)
        .with_context_size(n_ctx)
        .with_template_variables(template_variables)
        .with_tools(tools.into_iter().map(|tool| tool.tool).collect());
    if let Some(n_threads) = n_threads {
        builder = builder.with_n_threads(n_threads);
    }
    if let Some(mtp) = mtp {
        builder = builder.with_mtp(mtp.into());
    }
    let chat = py.detach(|| builder.build()).map_err(err)?;
    let max_tokens = validate_output_limit(&chat, max_tokens, py)?;
    let stream = py
        .detach(|| chat.completion_stream(messages, completion_options, max_tokens, true))
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(render_miette(&e)))?;
    Ok(stream)
}

fn completion_stream_for(
    state: &NobodyWhoState,
    request: CompletionRequest,
    py: Python<'_>,
) -> PyResult<ChatCompletionStream> {
    let (model, model_source) = state.model_for(request.model, py)?;
    let inner = request_completion_stream(model, request.messages, request.options, py)?;
    Ok(ChatCompletionStream::new(
        inner,
        model_source,
        request.id_prefix,
    ))
}

static COMPLETION_IDS: AtomicU64 = AtomicU64::new(1);

fn serialized_response(value: &impl Serialize) -> PyResult<serde_json::Value> {
    serde_json::to_value(value).map_err(|error| {
        pyo3::exceptions::PyRuntimeError::new_err(format!("failed to serialize response: {error}"))
    })
}

fn response_field(value: &impl Serialize, key: &str, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let value = serialized_response(value)?;
    let field = value
        .get(key)
        .ok_or_else(|| pyo3::exceptions::PyKeyError::new_err(key.to_owned()))?;
    pythonize::pythonize(py, field)
        .map(Bound::unbind)
        .map_err(|error| pyo3::exceptions::PyRuntimeError::new_err(error.to_string()))
}

fn response_dict(value: &impl Serialize, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let value = serialized_response(value)?;
    pythonize::pythonize(py, &value)
        .map(Bound::unbind)
        .map_err(|error| pyo3::exceptions::PyRuntimeError::new_err(error.to_string()))
}

fn response_keys(value: &impl Serialize) -> PyResult<Vec<String>> {
    let value = serialized_response(value)?;
    Ok(value
        .as_object()
        .map(|fields| fields.keys().cloned().collect())
        .unwrap_or_default())
}

fn response_repr(value: &impl Serialize) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|error| format!("<response serialization failed: {error}>"))
}

macro_rules! response_mapping_methods {
    ($name:ty) => {
        #[pymethods]
        impl $name {
            fn __getitem__(&self, key: &str, py: Python<'_>) -> PyResult<Py<PyAny>> {
                response_field(self, key, py)
            }

            fn __len__(&self) -> PyResult<usize> {
                Ok(response_keys(self)?.len())
            }

            fn keys(&self) -> PyResult<Vec<String>> {
                response_keys(self)
            }

            #[pyo3(signature = () -> "dict")]
            fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                response_dict(self, py)
            }

            #[pyo3(signature = () -> "dict")]
            fn model_dump(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                response_dict(self, py)
            }

            fn __repr__(&self) -> String {
                response_repr(self)
            }
        }
    };
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct CompletionUsage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub total_tokens: usize,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionFunction {
    pub name: String,
    pub arguments: String,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionToolCall {
    pub index: usize,
    pub id: String,
    #[serde(rename = "type")]
    pub r#type: String,
    pub function: ChatCompletionFunction,
}

/// Assistant message returned by a chat completion.
#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionMessage {
    pub role: String,
    pub content: Option<String>,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ChatCompletionToolCall>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionChoice {
    pub index: usize,
    pub message: ChatCompletionMessage,
    pub finish_reason: String,
}

/// OpenAI-shaped chat completion result.
#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletion {
    pub id: String,
    pub object: String,
    pub created: u64,
    pub model: String,
    pub choices: Vec<ChatCompletionChoice>,
    pub usage: CompletionUsage,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionDelta {
    pub role: Option<String>,
    pub content: Option<String>,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ChatCompletionToolCall>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionChunkChoice {
    pub index: usize,
    pub delta: ChatCompletionDelta,
    pub finish_reason: Option<String>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ChatCompletionChunk {
    pub id: String,
    pub object: String,
    pub created: u64,
    pub model: String,
    pub choices: Vec<ChatCompletionChunkChoice>,
    pub usage: Option<CompletionUsage>,
}

/// A text block inside a Responses output message.
#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ResponseOutputText {
    #[serde(rename = "type")]
    pub r#type: String,
    pub text: String,
    pub annotations: Vec<HashMap<String, String>>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ResponseOutputMessage {
    pub id: String,
    #[serde(rename = "type")]
    pub r#type: String,
    pub status: String,
    pub role: String,
    pub content: Vec<ResponseOutputText>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ResponseUsage {
    pub input_tokens: usize,
    pub output_tokens: usize,
    pub total_tokens: usize,
}

/// OpenAI Responses-shaped result.
#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct Response {
    pub id: String,
    pub object: String,
    pub created_at: f64,
    pub status: String,
    pub model: String,
    pub output: Vec<ResponseOutputMessage>,
    pub usage: ResponseUsage,
    pub error: Option<String>,
    pub incomplete_details: Option<HashMap<String, String>>,
}

#[pyclass(get_all, skip_from_py_object)]
#[derive(Clone, Serialize)]
pub struct ResponseStreamEvent {
    #[serde(rename = "type")]
    pub r#type: String,
    pub delta: Option<String>,
    pub response: Option<Response>,
}

response_mapping_methods!(CompletionUsage);
response_mapping_methods!(ChatCompletionFunction);
response_mapping_methods!(ChatCompletionToolCall);
response_mapping_methods!(ChatCompletionMessage);
response_mapping_methods!(ChatCompletionChoice);
response_mapping_methods!(ChatCompletion);
response_mapping_methods!(ChatCompletionDelta);
response_mapping_methods!(ChatCompletionChunkChoice);
response_mapping_methods!(ChatCompletionChunk);
response_mapping_methods!(ResponseOutputText);
response_mapping_methods!(ResponseOutputMessage);
response_mapping_methods!(ResponseUsage);
response_mapping_methods!(ResponseStreamEvent);

#[pymethods]
impl Response {
    /// All output text blocks concatenated in output order.
    #[getter]
    fn output_text(&self) -> String {
        self.output
            .iter()
            .flat_map(|item| &item.content)
            .map(|content| content.text.as_str())
            .collect()
    }

    fn __getitem__(&self, key: &str, py: Python<'_>) -> PyResult<Py<PyAny>> {
        response_field(self, key, py)
    }

    fn __len__(&self) -> PyResult<usize> {
        Ok(response_keys(self)?.len())
    }

    fn keys(&self) -> PyResult<Vec<String>> {
        response_keys(self)
    }

    #[pyo3(signature = () -> "dict")]
    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        response_dict(self, py)
    }

    #[pyo3(signature = () -> "dict")]
    fn model_dump(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        response_dict(self, py)
    }

    fn __repr__(&self) -> String {
        response_repr(self)
    }
}

// ---------------------------------------------------------------------------
// SpeechToText
// ---------------------------------------------------------------------------

/// `SpeechToText` transcribes speech to text using a Whisper ONNX model.
///
/// `source` is a HuggingFace repo (`hf://owner/repo`, e.g.
/// `"hf://onnx-community/whisper-base"`) or a local directory path. `language`
/// is an ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
/// `quantization` selects the ONNX precision variant to download and load: one
/// of `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`,
/// `"q4f16"`, `"quantized"`; omit or pass `None` to use `"default"`.
///
/// Example::
///
///     stt = nobodywho.SpeechToText("hf://onnx-community/whisper-base")
///     text = stt.transcribe_file("recording.mp3").completed()
///
///     # Or stream tokens:
///     for piece in stt.transcribe_file("recording.mp3"):
///         print(piece, end="", flush=True)
#[pyclass]
pub struct SpeechToText {
    stt: nobodywho::speech_to_text::SpeechToText,
}

#[pymethods]
impl SpeechToText {
    #[new]
    #[pyo3(signature = (source, language = None, quantization = None))]
    pub fn new(
        source: &str,
        language: Option<&str>,
        quantization: Option<&str>,
        py: Python,
    ) -> PyResult<Self> {
        let mut cfg = nobodywho::speech_to_text::WhisperConfig::new(source);
        cfg.language = language.map(String::from);
        if let Some(quantization) = quantization {
            cfg.quantization = quantization.to_string();
        }
        let stt = py
            .detach(|| {
                nobodywho::speech_to_text::SpeechToText::new(
                    nobodywho::speech_to_text::SpeechToTextConfig::Whisper(cfg),
                )
            })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(Self { stt })
    }

    /// Asynchronously load an SpeechToText model.
    ///
    /// This static method loads the model asynchronously, which is useful for loading large models
    /// without blocking the async event loop. The blocking model load operation is offloaded to
    /// a background thread, allowing other async tasks to continue running.
    ///
    /// Args:
    ///     source: HuggingFace repo (`hf://owner/repo`) or a local directory path.
    ///     language: ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
    ///     quantization: ONNX precision variant to download and load: one of
    ///         `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`, `"q4f16"`, `"quantized"`;
    ///         omit or pass `None` to use `"default"`.
    ///
    /// Returns:
    ///     An SpeechToText instance wrapped in an awaitable (async function returns a coroutine)
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded
    #[staticmethod]
    #[pyo3(signature = (source, language = None, quantization = None))]
    pub async fn load(
        source: String,
        language: Option<String>,
        quantization: Option<String>,
    ) -> PyResult<Self> {
        tokio::task::spawn_blocking(move || {
            let mut cfg = nobodywho::speech_to_text::WhisperConfig::new(&source);
            cfg.language = language;
            if let Some(quantization) = quantization {
                cfg.quantization = quantization;
            }
            nobodywho::speech_to_text::SpeechToText::new(
                nobodywho::speech_to_text::SpeechToTextConfig::Whisper(cfg),
            )
        })
        .await
        .map_err(|e| {
            pyo3::exceptions::PyRuntimeError::new_err(format!(
                "SpeechToText load task panicked: {e}"
            ))
        })?
        .map(|stt| Self { stt })
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Transcribe an audio file (WAV / MP3). Returns a `TokenStream`.
    pub fn transcribe_file(&self, path: &str, py: Python) -> PyResult<TokenStream> {
        let stream = py
            .detach(|| self.stt.transcribe_file_stream(path))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(TokenStream {
            inner: SyncStreamInner::SpeechToText(stream),
        })
    }

    /// Transcribe raw i16 PCM samples from a microphone. Returns a `TokenStream`.
    pub fn transcribe_pcm(
        &self,
        samples: Vec<i16>,
        sample_rate: u32,
        py: Python,
    ) -> PyResult<TokenStream> {
        let stream = py
            .detach(|| self.stt.transcribe_pcm_stream(samples, sample_rate))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(TokenStream {
            inner: SyncStreamInner::SpeechToText(stream),
        })
    }
}

/// `SpeechToTextAsync` is the async variant of `SpeechToText`.
#[pyclass]
pub struct SpeechToTextAsync {
    stt: nobodywho::speech_to_text::SpeechToText,
}

#[pymethods]
impl SpeechToTextAsync {
    #[new]
    #[pyo3(signature = (source, language = None, quantization = None))]
    pub fn new(
        source: &str,
        language: Option<&str>,
        quantization: Option<&str>,
        py: Python,
    ) -> PyResult<Self> {
        let mut cfg = nobodywho::speech_to_text::WhisperConfig::new(source);
        cfg.language = language.map(String::from);
        if let Some(quantization) = quantization {
            cfg.quantization = quantization.to_string();
        }
        let stt = py
            .detach(|| {
                nobodywho::speech_to_text::SpeechToText::new(
                    nobodywho::speech_to_text::SpeechToTextConfig::Whisper(cfg),
                )
            })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(Self { stt })
    }

    /// Asynchronously load an SpeechToText model.
    ///
    /// This static method loads the model asynchronously, which is useful for loading large models
    /// without blocking the async event loop. The blocking model load operation is offloaded to
    /// a background thread, allowing other async tasks to continue running.
    ///
    /// Args:
    ///     source: HuggingFace repo (`hf://owner/repo`) or a local directory path.
    ///     language: ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
    ///     quantization: ONNX precision variant to download and load: one of
    ///         `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`, `"q4f16"`, `"quantized"`;
    ///         omit or pass `None` to use `"default"`.
    ///
    /// Returns:
    ///     An SpeechToTextAsync instance wrapped in an awaitable (async function returns a coroutine)
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded
    #[staticmethod]
    #[pyo3(signature = (source, language = None, quantization = None))]
    pub async fn load(
        source: String,
        language: Option<String>,
        quantization: Option<String>,
    ) -> PyResult<Self> {
        tokio::task::spawn_blocking(move || {
            let mut cfg = nobodywho::speech_to_text::WhisperConfig::new(&source);
            cfg.language = language;
            if let Some(quantization) = quantization {
                cfg.quantization = quantization;
            }
            nobodywho::speech_to_text::SpeechToText::new(
                nobodywho::speech_to_text::SpeechToTextConfig::Whisper(cfg),
            )
        })
        .await
        .map_err(|e| {
            pyo3::exceptions::PyRuntimeError::new_err(format!(
                "SpeechToText load task panicked: {e}"
            ))
        })?
        .map(|stt| Self { stt })
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    pub fn transcribe_file(&self, path: String) -> PyResult<TokenStreamAsync> {
        let stream = self
            .stt
            .transcribe_file_stream_async(path)
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(TokenStreamAsync {
            inner: std::sync::Arc::new(tokio::sync::Mutex::new(AsyncStreamInner::SpeechToText(
                stream,
            ))),
        })
    }

    pub fn transcribe_pcm(
        &self,
        samples: Vec<i16>,
        sample_rate: u32,
    ) -> PyResult<TokenStreamAsync> {
        let stream = self
            .stt
            .transcribe_pcm_stream_async(samples, sample_rate)
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(TokenStreamAsync {
            inner: std::sync::Arc::new(tokio::sync::Mutex::new(AsyncStreamInner::SpeechToText(
                stream,
            ))),
        })
    }
}

// ---------------------------------------------------------------------------
// VoiceActivityDetection
// ---------------------------------------------------------------------------

/// `VoiceActivityDetection.push` always returns one of these: `Speech`/`Silence`
/// for the confirmed state when unchanged since the last call, or
/// `SpeechStarted`/`SpeechEnded` on the call that confirmed the transition.
#[pyclass(eq, eq_int, skip_from_py_object)]
#[derive(Clone, Copy, PartialEq)]
pub enum VoiceActivityDetectionEvent {
    Speech,
    SpeechStarted,
    SpeechEnded,
    Silence,
}

impl From<nobodywho::voice_activity_detection::VoiceActivityDetectionEvent>
    for VoiceActivityDetectionEvent
{
    fn from(e: nobodywho::voice_activity_detection::VoiceActivityDetectionEvent) -> Self {
        match e {
            nobodywho::voice_activity_detection::VoiceActivityDetectionEvent::Speech => {
                VoiceActivityDetectionEvent::Speech
            }
            nobodywho::voice_activity_detection::VoiceActivityDetectionEvent::SpeechStarted => {
                VoiceActivityDetectionEvent::SpeechStarted
            }
            nobodywho::voice_activity_detection::VoiceActivityDetectionEvent::SpeechEnded => {
                VoiceActivityDetectionEvent::SpeechEnded
            }
            nobodywho::voice_activity_detection::VoiceActivityDetectionEvent::Silence => {
                VoiceActivityDetectionEvent::Silence
            }
        }
    }
}

/// `VoiceActivityDetection` detects speech start/end from streaming, live audio using Silero VAD.
///
/// `source` is a HuggingFace repo (`hf://owner/repo`) or local directory path
/// for the Silero VAD ONNX model; omit or pass `None` to use the default
/// (`hf://onnx-community/silero-vad`). `sample_rate` is the rate of the
/// buffers you'll pass to `push` — anything other than 16kHz is resampled
/// internally.
///
/// Example::
///
///     from nobodywho import VoiceActivityDetection, VoiceActivityDetectionEvent
///
///     vad = VoiceActivityDetection(sample_rate=16000)
///     for chunk in mic_chunks():
///         if vad.push(chunk) == VoiceActivityDetectionEvent.SpeechEnded:
///             audio = vad.finish()
///             break
#[pyclass]
pub struct VoiceActivityDetection {
    // Core type is Send but not Sync (rubato's resampler isn't); pyclass
    // fields must be Sync, so wrap in a Mutex to satisfy that.
    vad: std::sync::Mutex<nobodywho::voice_activity_detection::VoiceActivityDetection>,
}

#[pymethods]
impl VoiceActivityDetection {
    #[new]
    #[pyo3(signature = (source = None, sample_rate = 16_000, threshold = None, min_silence_duration_ms = None, min_speech_duration_ms = None, preroll_duration_ms = None))]
    pub fn new(
        source: Option<&str>,
        sample_rate: u32,
        threshold: Option<f32>,
        min_silence_duration_ms: Option<u32>,
        min_speech_duration_ms: Option<u32>,
        preroll_duration_ms: Option<u32>,
        py: Python,
    ) -> PyResult<Self> {
        let defaults = nobodywho::voice_activity_detection::VoiceActivityDetectionConfig::default();
        let config = nobodywho::voice_activity_detection::VoiceActivityDetectionConfig {
            source: source.map(String::from).unwrap_or(defaults.source),
            sample_rate,
            threshold: threshold.unwrap_or(defaults.threshold),
            min_silence_duration_ms: min_silence_duration_ms
                .unwrap_or(defaults.min_silence_duration_ms),
            min_speech_duration_ms: min_speech_duration_ms
                .unwrap_or(defaults.min_speech_duration_ms),
            preroll_duration_ms: preroll_duration_ms.unwrap_or(defaults.preroll_duration_ms),
        };
        let vad = py
            .detach(|| nobodywho::voice_activity_detection::VoiceActivityDetection::new(config))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;
        Ok(Self {
            vad: std::sync::Mutex::new(vad),
        })
    }

    /// Feed the newest chunk of audio (not the whole accumulated buffer —
    /// `VoiceActivityDetection` tracks the current turn internally). Always
    /// returns the current confirmed state: `Speech`/`Silence` if unchanged
    /// since the last call, or `SpeechStarted`/`SpeechEnded` on the call that
    /// confirmed the transition.
    pub fn push(&self, chunk: Vec<i16>, py: Python) -> PyResult<VoiceActivityDetectionEvent> {
        py.detach(|| self.vad.lock().unwrap().push(&chunk))
            .map(Into::into)
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Return the current turn's captured audio (from the confirmed
    /// `VoiceActivityDetectionEvent.SpeechStarted`, including a small pre-roll, through to
    /// `VoiceActivityDetectionEvent.SpeechEnded`) and reset internal state for the next turn.
    /// Empty if speech was never confirmed.
    pub fn finish(&self, py: Python) -> Vec<i16> {
        py.detach(|| self.vad.lock().unwrap().finish())
    }

    /// Detect every speech segment in a complete audio buffer, returning
    /// each segment's audio (with a short pre-roll) in order. Unlike `push`,
    /// correctly finds every segment regardless of buffer size — use this
    /// for offline/batch processing instead of live streaming.
    ///
    /// Example::
    ///
    ///     for audio in vad.segment(full_recording):
    ///         transcribe(audio)
    pub fn segment(&self, samples: Vec<i16>, py: Python) -> PyResult<Vec<Vec<i16>>> {
        py.detach(|| self.vad.lock().unwrap().segment(&samples))
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Token streams (shared by Chat and SpeechToText)
// ---------------------------------------------------------------------------

// Type-erased inner for sync streams — lets Chat and SpeechToText share one pyclass.
enum SyncStreamInner {
    Chat(nobodywho::chat::TokenStream),
    SpeechToText(nobodywho::stream::TokenStream<nobodywho::errors::SpeechToTextError>),
}

impl SyncStreamInner {
    fn next_token(&mut self) -> Result<Option<String>, String> {
        match self {
            Self::Chat(s) => s.next_token().map_err(|e| render_miette(&e)),
            Self::SpeechToText(s) => s.next_token().map_err(|e| e.to_string()),
        }
    }
    fn completed(&mut self) -> Result<String, String> {
        match self {
            Self::Chat(s) => s.completed().map_err(|e| render_miette(&e)),
            Self::SpeechToText(s) => s.completed().map_err(|e| e.to_string()),
        }
    }
}

// Type-erased inner for async streams.
enum AsyncStreamInner {
    Chat(nobodywho::chat::TokenStreamAsync),
    SpeechToText(nobodywho::stream::TokenStreamAsync<nobodywho::errors::SpeechToTextError>),
}

impl AsyncStreamInner {
    async fn next_token(&mut self) -> Result<Option<String>, String> {
        match self {
            Self::Chat(s) => s.next_token().await.map_err(|e| render_miette(&e)),
            Self::SpeechToText(s) => s.next_token().await.map_err(|e| e.to_string()),
        }
    }
    async fn completed(&mut self) -> Result<String, String> {
        match self {
            Self::Chat(s) => s.completed().await.map_err(|e| render_miette(&e)),
            Self::SpeechToText(s) => s.completed().await.map_err(|e| e.to_string()),
        }
    }
}

/// `TokenStream` is returned by `Chat.ask`, `SpeechToText.transcribe_file`, and `SpeechToText.transcribe_pcm`.
/// Iterate over it token-by-token or call `.completed()` for the full text at once.
/// Also see `TokenStreamAsync` for the async variant.

fn parse_text_to_speech_device(
    device: &str,
) -> PyResult<nobodywho::text_to_speech::TextToSpeechDevice> {
    match device.to_ascii_lowercase().as_str() {
        "auto" => Ok(nobodywho::text_to_speech::TextToSpeechDevice::Auto),
        "cpu" => Ok(nobodywho::text_to_speech::TextToSpeechDevice::Cpu),
        "cuda" => Ok(nobodywho::text_to_speech::TextToSpeechDevice::Cuda),
        _ => Err(pyo3::exceptions::PyValueError::new_err(
            "device must be one of 'auto', 'cpu', or 'cuda'",
        )),
    }
}

fn parse_text_to_speech_architecture(
    architecture: &str,
) -> PyResult<nobodywho::text_to_speech::TextToSpeechArchitecture> {
    architecture.parse().map_err(|()| {
        pyo3::exceptions::PyValueError::new_err(
            "architecture must be one of 'kokoro', 'pocket-tts', or 'supertonic'",
        )
    })
}

fn build_text_to_speech_config(
    source: std::path::PathBuf,
    architecture: Option<&str>,
    voice: Option<String>,
    language: Option<String>,
    speed: Option<f32>,
    steps: Option<usize>,
    silence_duration: Option<f32>,
    precision: Option<String>,
    temperature: Option<f32>,
    huggingface_token: Option<String>,
) -> PyResult<nobodywho::text_to_speech::TextToSpeechConfig> {
    let source = source.to_str().ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err(format!(
            "Path contains invalid UTF-8: {}",
            source.display()
        ))
    })?;
    let architecture = architecture
        .map(parse_text_to_speech_architecture)
        .transpose()?;
    let mut config = nobodywho::text_to_speech::TextToSpeechConfig::from_source(source, architecture).ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err(
            "architecture is required for unknown TextToSpeech sources; pass architecture='kokoro', architecture='pocket-tts', or architecture='supertonic'",
        )
    })?;

    match &mut config {
        nobodywho::text_to_speech::TextToSpeechConfig::Kokoro(config) => {
            if let Some(voice) = voice {
                config.voice = voice;
            }
            if let Some(language) = language {
                config.language = language;
            }
            if let Some(speed) = speed {
                config.speed = speed;
            }
        }
        nobodywho::text_to_speech::TextToSpeechConfig::PocketTts(config) => {
            if let Some(voice) = voice {
                config.voice = voice;
            }
            if let Some(language) = language {
                config.language = language;
            }
            if let Some(steps) = steps {
                config.lsd_steps = steps;
            }
            if let Some(precision) = precision {
                config.precision = match precision.to_ascii_lowercase().as_str() {
                    "int8" => nobodywho::text_to_speech::PocketTtsPrecision::Int8,
                    "fp32" => nobodywho::text_to_speech::PocketTtsPrecision::Fp32,
                    _ => {
                        return Err(pyo3::exceptions::PyValueError::new_err(
                            "precision must be 'int8' or 'fp32' for Pocket TTS",
                        ));
                    }
                };
            }
            if let Some(temperature) = temperature {
                config.temperature = temperature;
            }
            config.huggingface_token = huggingface_token;
        }
        nobodywho::text_to_speech::TextToSpeechConfig::Supertonic(config) => {
            if let Some(voice) = voice {
                config.voice = voice;
            }
            if let Some(language) = language {
                config.language = language;
            }
            if let Some(speed) = speed {
                config.speed = speed;
            }
            if let Some(steps) = steps {
                config.steps = steps;
            }
            if let Some(silence_duration) = silence_duration {
                config.silence_duration = silence_duration;
            }
        }
    }
    Ok(config)
}

/// `TextToSpeech` synthesizes speech to WAV bytes.
#[pyclass]
pub struct TextToSpeech {
    tts: nobodywho::text_to_speech::TextToSpeech,
}

#[pymethods]
impl TextToSpeech {
    /// Create a TextToSpeech synthesizer.
    ///
    /// Args:
    ///     source: Local model directory or HuggingFace repo (`hf://owner/repo`).
    ///     architecture: "kokoro", "pocket-tts", or "supertonic". Required for local or unknown sources.
    ///         Sources containing an architecture name infer it when omitted.
    ///     voice: Voice name. Architecture default is used when omitted.
    ///     language: Language code. Architecture default is used when omitted.
    ///     speed: Speaking speed. Architecture default is used when omitted.
    ///     steps: Supertonic denoising steps or Pocket TTS LSD steps.
    ///     silence_duration: Supertonic silence between chunks in seconds.
    ///     precision: Pocket TTS precision: "int8" or "fp32".
    ///     temperature: Pocket TTS generation temperature.
    ///     huggingface_token: Pocket TTS voice-state access token. Uses `HF_TOKEN` when omitted.
    ///     device: "auto", "cpu", or "cuda". Defaults to "auto".
    #[new]
    #[pyo3(signature = (source: "os.PathLike | str", architecture: "typing.Literal['kokoro', 'pocket-tts', 'supertonic'] | None" = None, voice = None, language = None, speed = None, steps = None, silence_duration = None, precision = None, temperature = None, huggingface_token = None, device: "typing.Literal['auto', 'cpu', 'cuda']" = "auto") -> "TextToSpeech")]
    pub fn new(
        source: std::path::PathBuf,
        architecture: Option<&str>,
        voice: Option<String>,
        language: Option<String>,
        speed: Option<f32>,
        steps: Option<usize>,
        silence_duration: Option<f32>,
        precision: Option<String>,
        temperature: Option<f32>,
        huggingface_token: Option<String>,
        device: &str,
    ) -> PyResult<Self> {
        let device = parse_text_to_speech_device(device)?;
        let config = build_text_to_speech_config(
            source,
            architecture,
            voice,
            language,
            speed,
            steps,
            silence_duration,
            precision,
            temperature,
            huggingface_token,
        )?;
        let tts =
            nobodywho::text_to_speech::TextToSpeech::with_device(config, device).map_err(err)?;
        Ok(Self { tts })
    }

    /// Synthesize text and return WAV bytes.
    pub fn synthesize(&self, text: String, py: Python<'_>) -> PyResult<Py<pyo3::types::PyBytes>> {
        let bytes = py.detach(|| self.tts.synthesize(text)).map_err(err)?;
        Ok(pyo3::types::PyBytes::new(py, &bytes).unbind())
    }

    /// Synthesize text asynchronously and return WAV bytes.
    pub async fn synthesize_async(&self, text: String) -> PyResult<Py<pyo3::types::PyBytes>> {
        let bytes = self.tts.synthesize_async(text).await.map_err(err)?;
        Python::attach(|py| Ok(pyo3::types::PyBytes::new(py, &bytes).unbind()))
    }
}

/// `TokenStream` represents an in-progress text completion. It is the return value of `Chat.ask`.
/// You can iterate over the tokens in a `TokenStream` using the normal python iterator protocol,
/// or by explicitly calling the `.next_token()` method.
/// If you want to wait for the entire response to be generated, you can call `.completed()`.
/// Also see `TokenStreamAsync`, for an async version of this class.
#[pyclass]
pub struct TokenStream {
    inner: SyncStreamInner,
}

#[pymethods]
impl TokenStream {
    pub fn next_token(&mut self, py: Python) -> PyResult<Option<String>> {
        py.detach(|| self.inner.next_token())
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }

    pub fn completed(&mut self, py: Python) -> PyResult<String> {
        py.detach(|| self.inner.completed())
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }

    pub fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    pub fn __next__(&mut self, py: Python) -> PyResult<Option<String>> {
        py.detach(|| self.inner.next_token())
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParsedResponseText {
    Content,
    Reasoning,
}

#[derive(Default)]
struct ReasoningStreamParser {
    reasoning: bool,
    pending: String,
}

impl ReasoningStreamParser {
    fn push(&mut self, token: &str) -> Vec<(ParsedResponseText, String)> {
        self.pending.push_str(token);
        self.drain(false)
    }

    fn finish(&mut self) -> Vec<(ParsedResponseText, String)> {
        self.drain(true)
    }

    fn drain(&mut self, finished: bool) -> Vec<(ParsedResponseText, String)> {
        let mut parsed = Vec::new();
        loop {
            let marker = if self.reasoning {
                "</think>"
            } else {
                "<think>"
            };
            if let Some(position) = self.pending.find(marker) {
                self.emit(position, &mut parsed);
                self.pending.drain(..marker.len());
                self.reasoning = !self.reasoning;
                continue;
            }
            let held = if finished {
                0
            } else {
                (1..marker.len())
                    .rev()
                    .find(|length| self.pending.ends_with(&marker[..*length]))
                    .unwrap_or(0)
            };
            self.emit(self.pending.len() - held, &mut parsed);
            break;
        }
        parsed
    }

    fn emit(&mut self, length: usize, parsed: &mut Vec<(ParsedResponseText, String)>) {
        if length == 0 {
            return;
        }
        let text = self.pending[..length].to_string();
        self.pending.drain(..length);
        parsed.push((
            if self.reasoning {
                ParsedResponseText::Reasoning
            } else {
                ParsedResponseText::Content
            },
            text,
        ));
    }
}

/// A streaming OpenAI-shaped chat completion.
#[pyclass]
pub struct ChatCompletionStream {
    /// An `Option` so `drop` can take it and drop it without the GIL.
    inner: Option<nobodywho::chat::CompletionStream>,
    id: String,
    model: String,
    created: u64,
    role_pending: bool,
    parser: ReasoningStreamParser,
    pending_deltas: VecDeque<(ParsedResponseText, String)>,
    pending_response: Option<nobodywho::chat::CompletionResponse>,
    completed: Option<ChatCompletion>,
}

impl Drop for ChatCompletionStream {
    fn drop(&mut self) {
        let inner = self.inner.take();
        Python::attach(|py| py.detach(|| drop(inner)));
    }
}

impl ChatCompletionStream {
    fn new(inner: nobodywho::chat::CompletionStream, model: String, id_prefix: &str) -> Self {
        let (id, created) = completion_identity(id_prefix);
        Self {
            inner: Some(inner),
            id,
            model,
            created,
            role_pending: true,
            parser: ReasoningStreamParser::default(),
            pending_deltas: VecDeque::new(),
            pending_response: None,
            completed: None,
        }
    }

    fn chunk(
        &self,
        delta: ChatCompletionDelta,
        finish_reason: Option<String>,
        usage: Option<CompletionUsage>,
    ) -> ChatCompletionChunk {
        ChatCompletionChunk {
            id: self.id.clone(),
            object: "chat.completion.chunk".to_string(),
            created: self.created,
            model: self.model.clone(),
            choices: vec![ChatCompletionChunkChoice {
                index: 0,
                delta,
                finish_reason,
            }],
            usage,
        }
    }

    fn next_chunk(&mut self, py: Python<'_>) -> PyResult<Option<ChatCompletionChunk>> {
        if self.completed.is_some() {
            return Ok(None);
        }
        if self.role_pending {
            self.role_pending = false;
            return Ok(Some(self.chunk(
                ChatCompletionDelta {
                    role: Some("assistant".to_string()),
                    content: None,
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                },
                None,
                None,
            )));
        }

        loop {
            if let Some((kind, text)) = self.pending_deltas.pop_front() {
                return Ok(Some(self.chunk(
                    ChatCompletionDelta {
                        role: None,
                        content:
                            matches!(kind, ParsedResponseText::Content).then_some(text.clone()),
                        reasoning_content:
                            matches!(kind, ParsedResponseText::Reasoning).then_some(text),
                        tool_calls: Vec::new(),
                    },
                    None,
                    None,
                )));
            }
            if let Some(response) = self.pending_response.take() {
                let completion = compatible_completion_result(
                    response,
                    self.id.clone(),
                    self.created,
                    self.model.clone(),
                );
                let choice = &completion.choices[0];
                let chunk = self.chunk(
                    ChatCompletionDelta {
                        role: None,
                        content: None,
                        reasoning_content: None,
                        tool_calls: choice.message.tool_calls.clone(),
                    },
                    Some(choice.finish_reason.clone()),
                    Some(completion.usage.clone()),
                );
                self.completed = Some(completion);
                return Ok(Some(chunk));
            }

            let inner = self.inner.as_mut().expect("stream used after drop");
            let chunk = py.detach(|| inner.next()).map_err(|error| {
                pyo3::exceptions::PyRuntimeError::new_err(render_miette(&error))
            })?;
            match chunk {
                Some(nobodywho::chat::CompletionChunk::Token(token)) => {
                    self.pending_deltas.extend(self.parser.push(&token));
                }
                Some(nobodywho::chat::CompletionChunk::Done(response)) => {
                    self.pending_deltas.extend(self.parser.finish());
                    self.pending_response = Some(response);
                }
                None => {
                    return Err(pyo3::exceptions::PyRuntimeError::new_err(
                        "completion stream ended without a response",
                    ));
                }
            }
        }
    }

    fn finish(&mut self, py: Python<'_>) -> PyResult<ChatCompletion> {
        while self.completed.is_none() {
            self.next_chunk(py)?.ok_or_else(|| {
                pyo3::exceptions::PyRuntimeError::new_err(
                    "completion stream ended without a response",
                )
            })?;
        }
        Ok(self.completed.clone().expect("completion was initialized"))
    }
}

#[pymethods]
impl ChatCompletionStream {
    fn completed(&mut self, py: Python<'_>) -> PyResult<ChatCompletion> {
        self.finish(py)
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<ChatCompletionChunk>> {
        self.next_chunk(py)
    }
}

/// A streaming Responses-style result.
#[pyclass]
pub struct ResponseStream {
    inner: ChatCompletionStream,
    completed: Option<Response>,
}

impl ResponseStream {
    fn new(inner: ChatCompletionStream) -> Self {
        Self {
            inner,
            completed: None,
        }
    }

    fn next_event(&mut self, py: Python<'_>) -> PyResult<Option<ResponseStreamEvent>> {
        if self.completed.is_some() {
            return Ok(None);
        }
        loop {
            let chunk = self.inner.next_chunk(py)?.ok_or_else(|| {
                pyo3::exceptions::PyRuntimeError::new_err(
                    "response stream ended without a response",
                )
            })?;
            let choice = chunk
                .choices
                .into_iter()
                .next()
                .expect("completion always has one choice");
            if let Some(delta) = choice.delta.content {
                return Ok(Some(ResponseStreamEvent {
                    r#type: "response.output_text.delta".to_string(),
                    delta: Some(delta),
                    response: None,
                }));
            }
            if choice.finish_reason.is_some() {
                let response = response_result(self.inner.finish(py)?);
                self.completed = Some(response.clone());
                return Ok(Some(ResponseStreamEvent {
                    r#type: "response.completed".to_string(),
                    delta: None,
                    response: Some(response),
                }));
            }
        }
    }

    fn finish(&mut self, py: Python<'_>) -> PyResult<Response> {
        while self.completed.is_none() {
            self.next_event(py)?.ok_or_else(|| {
                pyo3::exceptions::PyRuntimeError::new_err(
                    "response stream ended without a response",
                )
            })?;
        }
        Ok(self.completed.clone().expect("response was initialized"))
    }
}

#[pymethods]
impl ResponseStream {
    fn completed(&mut self, py: Python<'_>) -> PyResult<Response> {
        self.finish(py)
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<ResponseStreamEvent>> {
        self.next_event(py)
    }
}

/// A stateless client for OpenAI-compatible local inference APIs.
#[pyclass]
pub struct NobodyWho {
    state: Arc<NobodyWhoState>,
}

#[pymethods]
impl NobodyWho {
    #[new]
    fn new() -> Self {
        Self {
            state: Arc::new(NobodyWhoState::default()),
        }
    }

    #[getter]
    fn chat(&self) -> ChatResource {
        ChatResource {
            state: Arc::clone(&self.state),
        }
    }

    #[getter]
    fn responses(&self) -> ResponsesResource {
        ResponsesResource {
            state: Arc::clone(&self.state),
        }
    }
}

/// The `chat` namespace on `NobodyWho`.
#[pyclass]
pub struct ChatResource {
    state: Arc<NobodyWhoState>,
}

#[pymethods]
impl ChatResource {
    #[getter]
    fn completions(&self) -> ChatCompletionsResource {
        ChatCompletionsResource {
            state: Arc::clone(&self.state),
        }
    }
}

/// The `chat.completions` namespace on `NobodyWho`.
#[pyclass]
pub struct ChatCompletionsResource {
    state: Arc<NobodyWhoState>,
}

#[pymethods]
impl ChatCompletionsResource {
    /// Create a completion from the complete conversation supplied in `messages`.
    #[pyo3(signature = (*, model: "Model | os.PathLike | str", messages: "list[dict]", temperature: "float | None" = None, top_p: "float | None" = None, seed: "int | None" = None, template_variables: "dict[str, bool] | None" = None, tools: "list[Tool] | None" = None, thinking: "bool | None" = None, max_tokens: "int | None" = None, max_completion_tokens: "int | None" = None, stream = false, n_ctx = 4096, n_threads: "int | None" = None, mtp: "MtpConfig | None" = None) -> "ChatCompletion | ChatCompletionStream")]
    fn create(
        &self,
        model: ModelOrPath,
        messages: &Bound<'_, PyAny>,
        temperature: Option<f32>,
        top_p: Option<f32>,
        seed: Option<u32>,
        template_variables: Option<HashMap<String, bool>>,
        tools: Option<Vec<Tool>>,
        thinking: Option<bool>,
        max_tokens: Option<usize>,
        max_completion_tokens: Option<usize>,
        stream: bool,
        n_ctx: u32,
        n_threads: Option<u32>,
        mtp: Option<MtpConfig>,
        py: Python<'_>,
    ) -> PyResult<Py<PyAny>> {
        if max_tokens.is_some() && max_completion_tokens.is_some() {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "pass max_tokens or max_completion_tokens, not both",
            ));
        }
        let messages = chat_messages_from_python(messages)?;
        let mut completion_stream = completion_stream_for(
            &self.state,
            CompletionRequest {
                model,
                messages,
                options: RequestOptions {
                    temperature,
                    top_p,
                    seed,
                    template_variables: template_variables.unwrap_or_default(),
                    tools: tools.unwrap_or_default(),
                    thinking,
                    max_tokens: max_completion_tokens.or(max_tokens),
                    n_ctx,
                    n_threads,
                    mtp,
                },
                id_prefix: "chatcmpl",
            },
            py,
        )?;
        if !stream {
            return Py::new(py, completion_stream.finish(py)?).map(Py::into_any);
        }
        Py::new(py, completion_stream).map(Py::into_any)
    }
}

/// The `responses` namespace on `NobodyWho`.
#[pyclass]
pub struct ResponsesResource {
    state: Arc<NobodyWhoState>,
}

#[pymethods]
impl ResponsesResource {
    /// Create a response from the complete input supplied in `input`.
    #[pyo3(signature = (*, model: "Model | os.PathLike | str", input: "str | list[dict]", instructions: "str | None" = None, temperature: "float | None" = None, top_p: "float | None" = None, seed: "int | None" = None, template_variables: "dict[str, bool] | None" = None, tools: "list[Tool] | None" = None, thinking: "bool | None" = None, max_output_tokens: "int | None" = None, stream = false, n_ctx = 4096, n_threads: "int | None" = None, mtp: "MtpConfig | None" = None) -> "Response | ResponseStream")]
    fn create(
        &self,
        model: ModelOrPath,
        input: &Bound<'_, PyAny>,
        instructions: Option<String>,
        temperature: Option<f32>,
        top_p: Option<f32>,
        seed: Option<u32>,
        template_variables: Option<HashMap<String, bool>>,
        tools: Option<Vec<Tool>>,
        thinking: Option<bool>,
        max_output_tokens: Option<usize>,
        stream: bool,
        n_ctx: u32,
        n_threads: Option<u32>,
        mtp: Option<MtpConfig>,
        py: Python<'_>,
    ) -> PyResult<Py<PyAny>> {
        let messages = response_messages_from_python(input, instructions)?;
        let completion_stream = completion_stream_for(
            &self.state,
            CompletionRequest {
                model,
                messages,
                options: RequestOptions {
                    temperature,
                    top_p,
                    seed,
                    template_variables: template_variables.unwrap_or_default(),
                    tools: tools.unwrap_or_default(),
                    thinking,
                    max_tokens: max_output_tokens,
                    n_ctx,
                    n_threads,
                    mtp,
                },
                id_prefix: "resp",
            },
            py,
        )?;
        let mut response_stream = ResponseStream::new(completion_stream);
        if !stream {
            return Py::new(py, response_stream.finish(py)?).map(Py::into_any);
        }
        Py::new(py, response_stream).map(Py::into_any)
    }
}

/// `TokenStreamAsync` is the async variant of `TokenStream`.
/// Supports `await stream.next_token()`, `await stream.completed()`, and `async for token in stream`.
#[pyclass]
pub struct TokenStreamAsync {
    inner: std::sync::Arc<tokio::sync::Mutex<AsyncStreamInner>>,
}

#[pymethods]
impl TokenStreamAsync {
    pub async fn next_token(&mut self) -> PyResult<Option<String>> {
        self.inner
            .lock()
            .await
            .next_token()
            .await
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }

    pub async fn completed(&mut self) -> PyResult<String> {
        self.inner
            .lock()
            .await
            .completed()
            .await
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)
    }

    pub fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    pub fn __anext__<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyAny>> {
        let locals = pyo3_async_runtimes::TaskLocals::with_running_loop(py)?.copy_context(py)?;
        let inner = self.inner.clone();
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, async move {
            match inner.lock().await.next_token().await {
                Ok(Some(t)) => Ok(t),
                Ok(None) => Err(pyo3::exceptions::PyStopAsyncIteration::new_err(())),
                Err(e) => Err(pyo3::exceptions::PyRuntimeError::new_err(e)),
            }
        })
    }
}

fn decision_request(
    state: &Bound<'_, PyAny>,
    questions: &Bound<'_, PyAny>,
) -> PyResult<nobodywho::decision::DecisionRequest> {
    Ok(nobodywho::decision::DecisionRequest {
        state: pythonize::depythonize(state)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?,
        questions: pythonize::depythonize(questions)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?,
    })
}

fn decision_error(error: nobodywho::errors::DecisionError) -> PyErr {
    match &error {
        nobodywho::errors::DecisionError::InvalidRequest(_)
        | nobodywho::errors::DecisionError::Read(
            nobodywho::errors::ReadError::InputExceedsContext { .. },
        ) => pyo3::exceptions::PyValueError::new_err(render_miette(&error)),
        _ => err(error),
    }
}

/// Typed decisions over text or JSON. See `DecisionAsync` for async inference.
#[pyclass]
pub struct Decision {
    decision: Option<nobodywho::decision::Decision>,
}

impl Drop for Decision {
    fn drop(&mut self) {
        let decision = self.decision.take();
        Python::attach(|py| py.detach(|| drop(decision)));
    }
}

#[pymethods]
impl Decision {
    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 1024) -> "Decision")]
    pub fn new(model: ModelOrPath, n_ctx: u32, py: Python<'_>) -> PyResult<Self> {
        let model = model.get_inner_model()?;
        let decision = py
            .detach(|| nobodywho::decision::Decision::new(model, n_ctx))
            .map_err(decision_error)?;
        Ok(Self {
            decision: Some(decision),
        })
    }

    #[pyo3(signature = (*, state: "object", questions: "dict") -> "dict")]
    pub fn decide(
        &self,
        state: Bound<'_, PyAny>,
        questions: Bound<'_, PyAny>,
        py: Python<'_>,
    ) -> PyResult<Py<PyAny>> {
        let request = decision_request(&state, &questions)?;
        let response = py
            .detach(|| {
                self.decision
                    .as_ref()
                    .expect("Decision used after drop")
                    .decide(request)
            })
            .map_err(decision_error)?;
        response_dict(&response, py)
    }
}

/// Async version of `Decision`.
#[pyclass]
pub struct DecisionAsync {
    decision: Option<nobodywho::decision::DecisionAsync>,
}

impl Drop for DecisionAsync {
    fn drop(&mut self) {
        let decision = self.decision.take();
        Python::attach(|py| py.detach(|| drop(decision)));
    }
}

#[pymethods]
impl DecisionAsync {
    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 1024) -> "DecisionAsync")]
    pub fn new(model: ModelOrPath, n_ctx: u32, py: Python<'_>) -> PyResult<Self> {
        let model = model.get_inner_model()?;
        let decision = py
            .detach(|| nobodywho::decision::DecisionAsync::new(model, n_ctx))
            .map_err(decision_error)?;
        Ok(Self {
            decision: Some(decision),
        })
    }

    #[pyo3(signature = (*, state: "object", questions: "dict") -> "dict")]
    pub async fn decide(&self, state: Py<PyAny>, questions: Py<PyAny>) -> PyResult<Py<PyAny>> {
        let request = Python::attach(|py| decision_request(state.bind(py), questions.bind(py)))?;
        let response = self
            .decision
            .as_ref()
            .expect("DecisionAsync used after drop")
            .decide(request)
            .await
            .map_err(decision_error)?;
        Python::attach(|py| response_dict(&response, py))
    }
}

/// `Encoder` will let you generate vector representations of text.
/// It must be initialized with a model that specifically supports generating embeddings.
/// A regular chat/text-generation model will not just work.
/// Once initialized, call `.encode()` for one string or `.encode_batch()` for multiple strings.
/// See `EncoderAsync` for the async version of this class.
#[pyclass]
pub struct Encoder {
    encoder: Option<tokio::sync::Mutex<nobodywho::encoder::Encoder>>,
}

impl Encoder {
    fn inner(&self) -> tokio::sync::MutexGuard<'_, nobodywho::encoder::Encoder> {
        self.encoder
            .as_ref()
            .expect("Encoder used after drop")
            .blocking_lock()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let encoder = self.encoder.take();
        Python::attach(|py| py.detach(|| drop(encoder)));
    }
}

#[pymethods]
impl Encoder {
    /// Create a new Encoder for generating text embeddings.
    ///
    /// Args:
    ///     model: An embedding model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum sequence length). Defaults to 4096.
    ///
    /// Returns:
    ///     An Encoder instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded or the context cannot be created
    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096) -> "Encoder")]
    pub fn new(model: ModelOrPath, n_ctx: u32, py: Python) -> PyResult<Self> {
        let nw_model = model.get_inner_model()?;
        let encoder = py
            .detach(|| nobodywho::encoder::Encoder::new(nw_model, n_ctx))
            .map_err(err)?;
        Ok(Self {
            encoder: Some(tokio::sync::Mutex::new(encoder)),
        })
    }

    /// Generate an embedding vector for the given text. This method blocks until complete.
    ///
    /// Args:
    ///     text: The text to encode
    ///
    /// Returns:
    ///     A list of floats representing the embedding vector
    ///
    /// Raises:
    ///     RuntimeError: If encoding fails
    pub fn encode(&self, text: String, py: Python) -> PyResult<Vec<f32>> {
        py.detach(|| {
            self.inner()
                .encode(text)
                .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}", e)))
        })
    }

    /// Generate embedding vectors for multiple texts in input order. This method blocks until complete.
    ///
    /// Args:
    ///     texts: The texts to encode
    ///
    /// Returns:
    ///     One embedding vector per input text, in input order
    ///
    /// Raises:
    ///     RuntimeError: If encoding fails
    pub fn encode_batch(&self, texts: Vec<String>, py: Python) -> PyResult<Vec<Vec<f32>>> {
        py.detach(|| {
            self.inner()
                .encode_batch(texts)
                .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}", e)))
        })
    }
}

/// This is the async version of the `Encoder` class. See the docs on `Encoder` for more detail.
#[pyclass]
pub struct EncoderAsync {
    encoder_handle: Option<nobodywho::encoder::EncoderAsync>,
}

impl EncoderAsync {
    fn inner(&self) -> &nobodywho::encoder::EncoderAsync {
        self.encoder_handle
            .as_ref()
            .expect("EncoderAsync used after drop")
    }
}

impl Drop for EncoderAsync {
    fn drop(&mut self) {
        let handle = self.encoder_handle.take();
        Python::attach(|py| py.detach(|| drop(handle)));
    }
}

#[pymethods]
impl EncoderAsync {
    /// Create a new async Encoder for generating text embeddings.
    ///
    /// Args:
    ///     model: An embedding model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum sequence length). Defaults to 4096.
    ///
    /// Returns:
    ///     An EncoderAsync instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded or the context cannot be created
    #[staticmethod]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096) -> "EncoderAsync")]
    pub async fn create(model: ModelOrPath, n_ctx: u32) -> PyResult<Self> {
        let worker = AsyncWorker::new();
        let nw_model = worker.run(move || model.get_inner_model()).await?;
        let encoder_handle = nobodywho::encoder::EncoderAsync::new(nw_model, n_ctx)
            .await
            .map_err(err)?;
        Ok(Self {
            encoder_handle: Some(encoder_handle),
        })
    }

    /// Generate an embedding vector for the given text asynchronously.
    ///
    /// Args:
    ///     text: The text to encode
    ///
    /// Returns:
    ///     A list of floats representing the embedding vector
    ///
    /// Raises:
    ///     RuntimeError: If encoding fails
    async fn encode(&self, text: String) -> PyResult<Vec<f32>> {
        self.inner().encode(text).await.map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "Failed to receive embedding: {e}"
            ))
        })
    }

    /// Generate embedding vectors for multiple texts asynchronously.
    ///
    /// Args:
    ///     texts: The texts to encode
    ///
    /// Returns:
    ///     One embedding vector per input text, in input order
    ///
    /// Raises:
    ///     RuntimeError: If encoding fails
    async fn encode_batch(&self, texts: Vec<String>) -> PyResult<Vec<Vec<f32>>> {
        self.inner().encode_batch(texts).await.map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "Failed to receive embeddings: {e}"
            ))
        })
    }
}

/// A `CrossEncoder` is a kind of encoder that is trained to compare similarity between two texts.
/// It is particularly useful for searching a list of texts with a query, to find the closest one.
/// `CrossEncoder` requires a model made specifically for cross-encoding.
/// See `CrossEncoderAsync` for the async version of this class.
#[pyclass]
pub struct CrossEncoder {
    crossencoder: Option<tokio::sync::Mutex<nobodywho::crossencoder::CrossEncoder>>,
}

impl CrossEncoder {
    fn inner(&self) -> tokio::sync::MutexGuard<'_, nobodywho::crossencoder::CrossEncoder> {
        self.crossencoder
            .as_ref()
            .expect("CrossEncoder used after drop")
            .blocking_lock()
    }
}

impl Drop for CrossEncoder {
    fn drop(&mut self) {
        let crossencoder = self.crossencoder.take();
        Python::attach(|py| py.detach(|| drop(crossencoder)));
    }
}

#[pymethods]
impl CrossEncoder {
    /// Create a new CrossEncoder for comparing text similarity.
    ///
    /// Args:
    ///     model: A cross-encoder model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum sequence length). Defaults to 4096.
    ///
    /// Returns:
    ///     A CrossEncoder instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded or the context cannot be created
    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096) -> "CrossEncoder")]
    pub fn new(model: ModelOrPath, n_ctx: u32, py: Python) -> PyResult<Self> {
        let nw_model = model.get_inner_model()?;
        let crossencoder = py
            .detach(|| nobodywho::crossencoder::CrossEncoder::new(nw_model, n_ctx))
            .map_err(err)?;
        Ok(Self {
            crossencoder: Some(tokio::sync::Mutex::new(crossencoder)),
        })
    }

    /// Compute similarity scores between a query and multiple documents. This method blocks.
    ///
    /// Args:
    ///     query: The query text
    ///     documents: List of documents to compare against the query
    ///
    /// Returns:
    ///     List of similarity scores (higher = more similar). Scores are in the same order as documents.
    ///
    /// Raises:
    ///     RuntimeError: If ranking fails
    pub fn rank(&self, query: String, documents: Vec<String>, py: Python) -> PyResult<Vec<f32>> {
        py.detach(|| {
            self.inner()
                .rank(query, documents)
                .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}", e)))
        })
    }

    /// Rank documents by similarity to query and return them sorted. This method blocks.
    ///
    /// Args:
    ///     query: The query text
    ///     documents: List of documents to compare against the query
    ///
    /// Returns:
    ///     List of (document, score) tuples sorted by descending similarity (most similar first).
    ///
    /// Raises:
    ///     RuntimeError: If ranking fails
    pub fn rank_and_sort(
        &self,
        query: String,
        documents: Vec<String>,
        py: Python,
    ) -> PyResult<Vec<(String, f32)>> {
        py.detach(|| {
            self.inner()
                .rank_and_sort(query, documents)
                .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}", e)))
        })
    }
}

/// This is the async version of `CrossEncoder`.
/// See the docs for `CrossEncoder` for more details.
#[pyclass]
pub struct CrossEncoderAsync {
    crossencoder_handle: Option<nobodywho::crossencoder::CrossEncoderAsync>,
}

impl CrossEncoderAsync {
    fn inner(&self) -> &nobodywho::crossencoder::CrossEncoderAsync {
        self.crossencoder_handle
            .as_ref()
            .expect("CrossEncoderAsync used after drop")
    }
}

impl Drop for CrossEncoderAsync {
    fn drop(&mut self) {
        let handle = self.crossencoder_handle.take();
        Python::attach(|py| py.detach(|| drop(handle)));
    }
}

#[pymethods]
impl CrossEncoderAsync {
    /// Create a new async CrossEncoder for comparing text similarity.
    ///
    /// Args:
    ///     model: A cross-encoder model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum sequence length). Defaults to 4096.
    ///
    /// Returns:
    ///     A CrossEncoderAsync instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded or the context cannot be created
    #[staticmethod]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096) -> "CrossEncoderAsync")]
    pub async fn create(model: ModelOrPath, n_ctx: u32) -> PyResult<Self> {
        let worker = AsyncWorker::new();
        let nw_model = worker.run(move || model.get_inner_model()).await?;
        let crossencoder_handle = nobodywho::crossencoder::CrossEncoderAsync::new(nw_model, n_ctx)
            .await
            .map_err(err)?;
        Ok(Self {
            crossencoder_handle: Some(crossencoder_handle),
        })
    }

    /// Compute similarity scores between a query and multiple documents asynchronously.
    ///
    /// Args:
    ///     query: The query text
    ///     documents: List of documents to compare against the query
    ///
    /// Returns:
    ///     List of similarity scores (higher = more similar). Scores are in the same order as documents.
    ///
    /// Raises:
    ///     RuntimeError: If ranking fails
    async fn rank(&self, query: String, documents: Vec<String>) -> PyResult<Vec<f32>> {
        self.inner().rank(query, documents).await.map_err(|e| {
            PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!(
                "Failed to receive ranking scores: {e}"
            ))
        })
    }

    /// Rank documents by similarity to query and return them sorted asynchronously.
    ///
    /// Args:
    ///     query: The query text
    ///     documents: List of documents to compare against the query
    ///
    /// Returns:
    ///     List of (document, score) tuples sorted by descending similarity (most similar first).
    ///
    /// Raises:
    ///     RuntimeError: If ranking fails
    async fn rank_and_sort(
        &self,
        query: String,
        documents: Vec<String>,
    ) -> PyResult<Vec<(String, f32)>> {
        self.inner()
            .rank_and_sort(query, documents)
            .await
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(format!("{}", e)))
    }
}

/// Tuning for MTP speculative decoding. Pass an instance as the `mtp`
/// argument to `Chat`/`ChatAsync` to enable MTP; leave it `None` to disable.
/// Requires the `Model` to have been loaded with a compatible `draft_model_path`.
// `from_py_object` opts into the `FromPyObject` derive so `MtpConfig` can be
// accepted by value as the `mtp` argument. pyo3 0.28 made this opt-in for
// `Clone` pyclasses; without it the build fails under `-D deprecated`.
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct MtpConfig {
    /// Maximum draft tokens proposed per speculative step (llama.cpp n_max).
    #[pyo3(get, set)]
    pub k_max: u32,
    /// Minimum draft-token probability the drafter will propose (llama.cpp p_min).
    #[pyo3(get, set)]
    pub p_min: f32,
}

#[pymethods]
impl MtpConfig {
    /// Create an MTP config. Defaults mirror core `MtpConfig::default()`.
    ///
    /// Args:
    ///     k_max: Max draft tokens proposed per speculative step. Defaults to 3.
    ///     p_min: Minimum draft-token probability accepted. Defaults to 0.0.
    #[new]
    #[pyo3(signature = (k_max = 3, p_min = 0.0))]
    fn new(k_max: u32, p_min: f32) -> Self {
        Self { k_max, p_min }
    }
}

impl From<MtpConfig> for nobodywho::chat::MtpConfig {
    fn from(c: MtpConfig) -> Self {
        nobodywho::chat::MtpConfig {
            k_max: c.k_max,
            p_min: c.p_min,
        }
    }
}

/// How a chat forgets old turns when its context is full. Pass an instance as the
/// `context_shift` argument to `Chat`/`ChatAsync`, or to `set_context_shift`.
/// A turn is a user message and everything up to the next one; system messages
/// are always kept.
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct ContextShiftOptions {
    /// `False` disables shifting, so a full context raises an error instead.
    #[pyo3(get, set)]
    pub enabled: bool,
    /// Turns always kept at the start of the history.
    #[pyo3(get, set)]
    pub keep_first_turns: usize,
    /// Turns always kept at the end of the history; at least 1.
    #[pyo3(get, set)]
    pub keep_last_turns: usize,
    target: nobodywho::chat::ShiftTarget,
}

/// A float (fraction of n_ctx) or an int (tokens) passed as a shift target.
struct ShiftTargetArg(nobodywho::chat::ShiftTarget);

impl FromPyObject<'_, '_> for ShiftTargetArg {
    type Error = PyErr;

    const INPUT_TYPE: pyo3::inspect::PyStaticExpr = type_hint_union!(
        <pyo3::types::PyFloat as PyTypeInfo>::TYPE_HINT,
        <pyo3::types::PyInt as PyTypeInfo>::TYPE_HINT
    );

    fn extract(target: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        use pyo3::types::{PyBool, PyFloat, PyInt};
        if target.is_instance_of::<PyFloat>() {
            Ok(Self(nobodywho::chat::ShiftTarget::Fraction(
                target.extract()?,
            )))
        } else if target.is_instance_of::<PyInt>() && !target.is_instance_of::<PyBool>() {
            Ok(Self(nobodywho::chat::ShiftTarget::Tokens(
                target.extract()?,
            )))
        } else {
            Err(pyo3::exceptions::PyTypeError::new_err(
                "target must be a float (fraction of n_ctx) or an int (tokens)",
            ))
        }
    }
}

#[pymethods]
impl ContextShiftOptions {
    /// Create context shift options. Defaults mirror the core defaults.
    ///
    /// Args:
    ///     enabled: Whether to shift at all. Defaults to True.
    ///     keep_first_turns: Turns always kept at the start. Defaults to 1.
    ///     keep_last_turns: Turns always kept at the end, at least 1. Defaults to 2.
    ///     target: Size the history is shrunk to: a float in (0, 1) for a fraction
    ///         of n_ctx, or an int for a number of tokens. Defaults to 0.5.
    #[new]
    #[pyo3(signature = (enabled = true, keep_first_turns = 1, keep_last_turns = 2, target: "float | int | None" = None))]
    fn new(
        enabled: bool,
        keep_first_turns: usize,
        keep_last_turns: usize,
        target: Option<ShiftTargetArg>,
    ) -> Self {
        Self {
            enabled,
            keep_first_turns,
            keep_last_turns,
            target: target.map_or(
                nobodywho::chat::ContextShiftOptions::default().target,
                |t| t.0,
            ),
        }
    }

    /// Size the history is shrunk to: a float for a fraction of n_ctx, or an int
    /// for a number of tokens.
    #[getter]
    fn target(&self) -> ShiftTargetOut {
        match self.target {
            nobodywho::chat::ShiftTarget::Fraction(f) => ShiftTargetOut::Fraction(f),
            nobodywho::chat::ShiftTarget::Tokens(t) => ShiftTargetOut::Tokens(t),
        }
    }

    /// Size the history is shrunk to: a float for a fraction of n_ctx, or an int
    /// for a number of tokens.
    #[setter]
    fn set_target(&mut self, target: ShiftTargetArg) {
        self.target = target.0;
    }
}

#[derive(IntoPyObject)]
enum ShiftTargetOut {
    Fraction(f32),
    Tokens(u32),
}

impl From<ContextShiftOptions> for Option<nobodywho::chat::ContextShiftOptions> {
    fn from(o: ContextShiftOptions) -> Self {
        o.enabled.then_some(nobodywho::chat::ContextShiftOptions {
            keep_first_turns: o.keep_first_turns,
            keep_last_turns: o.keep_last_turns,
            target: o.target,
        })
    }
}

/// `Chat` is a general-purpose class for interacting with instruction-tuned conversational LLMs.
/// It should be initialized with a turn-taking LLM, which includes a chat template.
/// On a `Chat` instance, you can call `.ask()` with the prompt you intend to pass to the model,
/// which returns a `TokenStream`, representing the generated response.
/// `Chat` also supports calling tools.
/// When initializing a `Chat`, you can also specify additional generation configuration, like
/// what tools to provide, what sampling strategy to use for choosing tokens, what system prompt
/// to use, whether to allow extended thinking, etc.
/// See `ChatAsync` for the async version of this class.
#[pyclass]
pub struct Chat {
    // Wrap in Option so we can take it in Drop to release the handle
    // while the GIL is temporarily dropped.
    chat_handle: Option<nobodywho::chat::ChatHandle>,
}

impl Chat {
    fn handle(&self) -> &nobodywho::chat::ChatHandle {
        self.chat_handle.as_ref().expect("Chat used after drop")
    }
}

impl Drop for Chat {
    fn drop(&mut self) {
        let handle = self.chat_handle.take();
        Python::attach(|py| py.detach(|| drop(handle)));
    }
}

#[pymethods]
impl Chat {
    /// Create a new Chat instance for conversational text generation.
    ///
    /// Args:
    ///     model: A chat model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum conversation length in tokens). Defaults to 4096.
    ///     system_prompt: System message to guide the model's behavior. Defaults to empty string.
    ///     template_variables: Dict of template variables to pass to the chat template (e.g., {"enable_thinking": True}). Defaults to empty dict.
    ///     tools: List of Tool instances the model can call. Defaults to empty list.
    ///     sampler: SamplerConfig for token selection. If not given, sampling settings
    ///         embedded in the model file (general.sampling.* metadata) are used when
    ///         present, otherwise SamplerConfig.default().
    ///     allow_thinking: DEPRECATED. Use template_variables={"enable_thinking": True} instead. If set, overrides enable_thinking in template_variables.
    ///     mtp: Optional MtpConfig to enable MTP speculative decoding on this chat.
    ///         Requires the `Model` to have been loaded with a compatible
    ///         `draft_model_path`. Adds around 5% to VRAM usage. Defaults to None.
    ///     n_threads: Number of CPU threads to use for inference. Defaults to None, which
    ///         detects the host's physical core count (performance cores only, on Apple
    ///         silicon) — hyperthreads and efficiency cores slow inference down. Set it
    ///         lower to leave CPU headroom for other work. Clamped to the logical CPU count.
    ///     context_shift: ContextShiftOptions for forgetting old turns when the context is
    ///         full. Defaults to None, which uses the default options.
    ///
    /// Returns:
    ///     A Chat instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded

    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096, system_prompt = None, template_variables: "dict[str, bool]" = std::collections::HashMap::<String, bool>::new(), tools: "list[Tool]" = Vec::<Tool>::new(), sampler: "SamplerConfig | None" = None, allow_thinking: "bool | None" = None, mtp: "MtpConfig | None" = None, n_threads: "int | None" = None, context_shift: "ContextShiftOptions | None" = None) -> "Chat")]
    pub fn new(
        model: ModelOrPath,
        n_ctx: u32,
        system_prompt: Option<&str>,
        template_variables: std::collections::HashMap<String, bool>,
        tools: Vec<Tool>,
        sampler: Option<SamplerConfig>,
        allow_thinking: Option<bool>,
        mtp: Option<MtpConfig>,
        n_threads: Option<u32>,
        context_shift: Option<ContextShiftOptions>,
        py: Python<'_>,
    ) -> PyResult<Self> {
        let nw_model = model.get_inner_model()?;

        // Handle deprecated allow_thinking parameter
        let mut template_vars = template_variables;
        if let Some(allow) = allow_thinking {
            let msg = std::ffi::CString::new(format!(
                "allow_thinking parameter is deprecated. Use template_variables={{\"enable_thinking\": {}}} instead.",
                allow
            )).unwrap();
            PyErr::warn(
                py,
                &py.get_type::<pyo3::exceptions::PyDeprecationWarning>(),
                &msg,
                1,
            )?;
            template_vars.insert("enable_thinking".to_string(), allow);
        }

        let build_result = py.detach(|| {
            let mut builder = nobodywho::chat::ChatBuilder::new(nw_model)
                .with_context_size(n_ctx)
                .with_tools(tools.into_iter().map(|t| t.tool).collect())
                .with_template_variables(template_vars)
                .with_system_prompt(system_prompt);
            if let Some(mtp) = mtp {
                builder = builder.with_mtp(mtp.into());
            }
            if let Some(n_threads) = n_threads {
                builder = builder.with_n_threads(n_threads);
            }
            if let Some(context_shift) = context_shift {
                builder = builder.with_context_shift(context_shift.into());
            }
            // When no sampler is given, leave it unset so the worker falls back
            // to sampling settings embedded in the GGUF (general.sampling.*),
            // and only then to the built-in default.
            if let Some(s) = sampler {
                builder = builder.with_sampler(s.sampler_config);
            }
            builder.build()
        });
        let chat_handle = build_result.map_err(err)?;

        Ok(Self {
            chat_handle: Some(chat_handle),
        })
    }

    /// Send a message to the model and get a streaming response.
    ///
    /// Args:
    ///     prompt: The user prompt to send (plain text or a multimodal Prompt)
    ///
    /// Blocks while the context is prefilled, then returns the stream.
    ///
    /// Returns:
    ///     A TokenStream that yields tokens as they are generated
    ///
    /// Raises:
    ///     ValueError: If prefilling the context fails
    #[pyo3(signature = (prompt: "str | Prompt") -> "TokenStream")]
    pub fn ask(&self, prompt: PromptOrText, py: Python) -> PyResult<TokenStream> {
        let prompt = prompt.into_prompt();
        let stream = py
            .detach(|| self.handle().ask(prompt))
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(render_miette(&e)))?;

        Ok(TokenStream {
            inner: SyncStreamInner::Chat(stream),
        })
    }

    /// Answer a full list of messages, replacing the chat history.
    ///
    /// The list is the entire conversation, used exactly as given. A system message at
    /// the front sets the chat's system prompt; leave it out and the prompt already on
    /// the chat is kept. A later one stays in the history, for the chat template to
    /// render in place. The response is added to the history, and the next `ask()`
    /// continues from there.
    ///
    /// The keyword arguments follow the same rule for the chat's other settings.
    ///
    /// Args:
    ///     messages: List of message dicts, each with a 'role' ('system', 'user',
    ///               'assistant' or 'tool') and a 'content'. A 'tool' message also
    ///               needs the 'name' of the tool it answers. Must not be empty and
    ///               must end in a user or tool message.
    ///     sampler: SamplerConfig to use from this turn on.
    ///     template_variables: Replaces the chat's template variables entirely.
    ///     tools: Tools to use from this turn on. Re-selects the chat template, so
    ///            the turn re-prefills from near token zero. [] removes the tools.
    ///
    /// Returns:
    ///     A TokenStream that yields tokens as they are generated
    ///
    /// Raises:
    ///     ValueError: If the message format or the conversation shape is invalid,
    ///         or prefilling the context fails
    #[pyo3(signature = (messages: "list[dict]", *, sampler: "SamplerConfig | None" = None, template_variables: "dict[str, bool] | None" = None, tools: "list[Tool] | None" = None) -> "TokenStream")]
    pub fn complete(
        &self,
        messages: Bound<'_, PyAny>,
        sampler: Option<SamplerConfig>,
        template_variables: Option<std::collections::HashMap<String, bool>>,
        tools: Option<Vec<Tool>>,
        py: Python,
    ) -> PyResult<TokenStream> {
        let messages = pythonize::depythonize(&messages)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        let options = py_completion_options(sampler, template_variables, tools);

        let stream = py
            .detach(|| self.handle().complete(messages, options))
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(render_miette(&e)))?;

        Ok(TokenStream {
            inner: SyncStreamInner::Chat(stream),
        })
    }

    /// Reset the conversation with a new system prompt and tools. Clears all chat history.
    ///
    /// Args:
    ///     system_prompt: New system message to guide the model's behavior
    ///     tools: New list of Tool instances the model can call
    ///
    /// Raises:
    ///     RuntimeError: If reset fails
    pub fn reset(
        &self,
        system_prompt: Option<String>,
        tools: Vec<Tool>,
        py: Python,
    ) -> PyResult<()> {
        py.detach(|| {
            self.handle()
                .reset_chat(system_prompt, tools.into_iter().map(|t| t.tool).collect())
                .map_err(err)
        })
    }

    /// Clear the chat history while keeping the system prompt and tools unchanged.
    ///
    /// Raises:
    ///     RuntimeError: If reset fails
    pub fn reset_history(&self, py: Python) -> PyResult<()> {
        py.detach(|| self.handle().reset_history().map_err(err))
    }

    /// DEPRECATED: Use set_template_variable("enable_thinking", value) instead.
    ///
    /// Enable or disable extended reasoning tokens for supported models.
    ///
    /// Args:
    ///     allow_thinking: If True, allows extended reasoning tokens
    ///
    /// Raises:
    ///     ValueError: If the setting cannot be changed
    pub fn set_allow_thinking(&self, allow_thinking: bool, py: Python) -> PyResult<()> {
        let msg = std::ffi::CString::new(format!(
            "set_allow_thinking is deprecated. Use set_template_variable(\"enable_thinking\", {}) instead.",
            allow_thinking
        )).unwrap();
        PyErr::warn(
            py,
            &py.get_type::<pyo3::exceptions::PyDeprecationWarning>(),
            &msg,
            1,
        )?;
        py.detach(|| {
            self.handle()
                .set_template_variable("enable_thinking".to_string(), allow_thinking)
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
        })
    }

    /// Set a single template variable
    ///
    /// Args:
    ///     name: The name of the template variable (e.g., "enable_thinking")
    ///     value: The boolean value for the variable
    ///
    /// Raises:
    ///     RuntimeError: If the variable cannot be set
    pub fn set_template_variable(&self, name: String, value: bool, py: Python) -> PyResult<()> {
        py.detach(|| {
            self.handle()
                .set_template_variable(name, value)
                .map_err(err)
        })
    }

    /// Set all template variables, replacing any existing ones.
    ///
    /// Args:
    ///     variables: Dict of template variable names to boolean values
    ///
    /// Raises:
    ///     RuntimeError: If the variables cannot be set
    pub fn set_template_variables(
        &self,
        variables: std::collections::HashMap<String, bool>,
        py: Python,
    ) -> PyResult<()> {
        py.detach(|| self.handle().set_template_variables(variables).map_err(err))
    }

    /// Get all template variables.
    ///
    /// Returns:
    ///     Dict of template variable names to boolean values
    ///
    /// Raises:
    ///     RuntimeError: If the variables cannot be retrieved
    pub fn get_template_variables(
        &self,
        py: Python,
    ) -> PyResult<std::collections::HashMap<String, bool>> {
        py.detach(|| {
            self.handle()
                .get_template_variables()
                .map(|vars| vars.into_iter().collect())
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }

    /// Get the current chat history as a list of message dictionaries.
    ///
    /// Returns:
    ///     List of message dicts, each with 'role' (str) and 'content' (str) keys.
    ///     Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]
    ///
    /// Raises:
    ///     RuntimeError: If retrieval fails
    #[pyo3(signature = () -> "list[dict]")]
    pub fn get_chat_history(&self, py: Python) -> PyResult<Py<PyAny>> {
        let msgs = py.detach(|| {
            self.handle()
                .get_chat_history()
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })?;

        pythonize::pythonize(py, &msgs)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
            .map(|bound| bound.unbind())
    }

    /// Replace the chat history with a new list of messages.
    ///
    /// Args:
    ///     msgs: List of message dicts, each with 'role' (str) and 'content' (str) keys.
    ///           Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]
    ///
    /// Raises:
    ///     ValueError: If message format is invalid
    ///     RuntimeError: If setting history fails
    #[pyo3(signature = (msgs: "list[dict]") -> "None")]
    pub fn set_chat_history(&self, msgs: Bound<'_, PyAny>, py: Python) -> PyResult<()> {
        let msgs = pythonize::depythonize(&msgs)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;

        py.detach(|| self.handle().set_chat_history(msgs).map_err(err))
    }

    /// Stop the current text generation immediately.
    ///
    /// This can be used to cancel an in-progress generation if the response is taking too long
    /// or is no longer needed.
    pub fn stop_generation(&self, py: Python) {
        py.detach(|| self.handle().stop_generation())
    }

    /// Update the list of tools available to the model without resetting chat history.
    ///
    /// Args:
    ///     tools: New list of Tool instances the model can call
    ///
    /// Raises:
    ///     RuntimeError: If updating tools fails
    pub fn set_tools(&self, tools: Vec<Tool>, py: Python) -> PyResult<()> {
        py.detach(|| {
            self.handle()
                .set_tools(tools.into_iter().map(|t| t.tool).collect())
                .map_err(err)
        })
    }

    /// Update the system prompt without resetting chat history.
    ///
    /// Args:
    ///     system_prompt: New system message to guide the model's behavior
    ///
    /// Raises:
    ///     RuntimeError: If the system prompt cannot be changed
    pub fn set_system_prompt(&self, system_prompt: Option<String>, py: Python) -> PyResult<()> {
        py.detach(|| self.handle().set_system_prompt(system_prompt).map_err(err))
    }

    /// Update how old turns are forgotten when the context is full.
    ///
    /// Args:
    ///     options: New ContextShiftOptions
    ///
    /// Raises:
    ///     RuntimeError: If the options are invalid for this chat's context size
    pub fn set_context_shift(&self, options: ContextShiftOptions, py: Python) -> PyResult<()> {
        py.detach(|| self.handle().set_context_shift(options.into()).map_err(err))
    }

    /// Update the sampler configuration without resetting chat history.
    ///
    /// Args:
    ///     sampler: New SamplerConfig for token selection
    ///
    /// Raises:
    ///     RuntimeError: If the sampler config cannot be changed
    pub fn set_sampler_config(&self, sampler: SamplerConfig, py: Python) -> PyResult<()> {
        py.detach(|| {
            self.handle()
                .set_sampler_config(sampler.sampler_config)
                .map_err(err)
        })
    }

    /// Get the current sampler configuration.
    ///
    /// Returns:
    ///     The current SamplerConfig used for token selection
    ///
    /// Raises:
    ///     RuntimeError: If the sampler config cannot be retrieved
    pub fn get_sampler_config(&self, py: Python) -> PyResult<SamplerConfig> {
        py.detach(|| {
            self.handle()
                .get_sampler_config()
                .map(|sampler_config| SamplerConfig { sampler_config })
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }

    /// Get context usage statistics.
    ///
    /// Returns:
    ///     ChatStats with context_size and context_used fields
    #[pyo3(signature = () -> "ChatStats")]
    pub fn stats(&self, py: Python) -> PyResult<ChatStats> {
        py.detach(|| {
            self.handle()
                .get_stats()
                .map(|s| ChatStats {
                    context_size: s.context_size,
                    context_used: s.context_used,
                })
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }

    /// MTP draft acceptance rate for the most recent generation, in [0.0, 1.0].
    ///
    /// Resets each generation. None when MTP is disabled or no drafts were proposed.
    ///
    /// Returns:
    ///     Optional[float]
    pub fn mtp_acceptance_rate(&self, py: Python) -> PyResult<Option<f32>> {
        py.detach(|| {
            self.handle()
                .mtp_acceptance_rate()
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }

    /// Get the current system prompt.
    ///
    /// Returns:
    ///     The current system prompt, or None if not set
    ///
    /// Raises:
    ///     RuntimeError: If the system prompt cannot be retrieved
    pub fn get_system_prompt(&self, py: Python) -> PyResult<Option<String>> {
        py.detach(|| {
            self.handle()
                .get_system_prompt()
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }

    /// Tokenize a prompt and return token IDs.
    ///
    /// Text tokens are returned as integers. Media embedding slots (images, audio)
    /// are returned as None — one None per context slot consumed.
    ///
    /// Note: tokenizing a prompt with images requires loading and processing those
    /// images through the projection model, so it is not a free operation.
    ///
    /// Args:
    ///     prompt: The text or multimodal Prompt to tokenize
    ///
    /// Returns:
    ///     list[int | None] — token IDs for text, None for each media embedding slot
    ///
    /// Raises:
    ///     RuntimeError: If tokenization fails
    #[pyo3(signature = (prompt: "str | Prompt") -> "list[int | None]")]
    pub fn tokenize(&self, prompt: PromptOrText, py: Python) -> PyResult<Vec<Option<i32>>> {
        py.detach(|| {
            self.handle()
                .tokenize(prompt.into_prompt())
                .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
        })
    }
}

/// This is the async version of the `Chat` class.
/// See the docs for the `Chat` class for more information.
#[pyclass]
pub struct ChatAsync {
    // Option so we can take it in Drop to release it with the GIL temporarily dropped.
    chat_handle: Option<nobodywho::chat::ChatHandleAsync>,
}

impl ChatAsync {
    fn handle(&self) -> &nobodywho::chat::ChatHandleAsync {
        self.chat_handle
            .as_ref()
            .expect("ChatAsync used after drop")
    }
}

impl Drop for ChatAsync {
    fn drop(&mut self) {
        let handle = self.chat_handle.take();
        Python::attach(|py| py.detach(|| drop(handle)));
    }
}

#[pymethods]
impl ChatAsync {
    /// Create a new async Chat instance for conversational text generation.
    ///
    /// Args:
    ///     model: A chat model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
    ///     n_ctx: Context size (maximum conversation length in tokens). Defaults to 4096.
    ///     system_prompt: System message to guide the model's behavior. Defaults to empty string.
    ///     template_variables: Dict of template variables to pass to the chat template (e.g., {"enable_thinking": True}). Defaults to empty dict.
    ///     tools: List of Tool instances the model can call. Defaults to empty list.
    ///     sampler: SamplerConfig for token selection. If not given, sampling settings
    ///         embedded in the model file (general.sampling.* metadata) are used when
    ///         present, otherwise SamplerConfig.default().
    ///     allow_thinking: DEPRECATED. Use template_variables={"enable_thinking": True} instead. If set, overrides enable_thinking in template_variables.
    ///     mtp: Optional MtpConfig to enable MTP speculative decoding on this chat.
    ///         Requires the `Model` to have been loaded with a compatible
    ///         `draft_model_path`. Adds around 5% to VRAM usage. Defaults to None.
    ///     n_threads: Number of CPU threads to use for inference. Defaults to None, which
    ///         detects the host's physical core count (performance cores only, on Apple
    ///         silicon) — hyperthreads and efficiency cores slow inference down. Set it
    ///         lower to leave CPU headroom for other work. Clamped to the logical CPU count.
    ///     context_shift: ContextShiftOptions for forgetting old turns when the context is
    ///         full. Defaults to None, which uses the default options.
    ///
    /// Returns:
    ///     A ChatAsync instance
    ///
    /// Raises:
    ///     RuntimeError: If the model cannot be loaded

    #[new]
    #[pyo3(signature = (model: "Model | os.PathLike | str", n_ctx = 4096, system_prompt = None, template_variables: "dict[str, bool]" = std::collections::HashMap::<String, bool>::new(), tools: "list[Tool]" = vec![], sampler: "SamplerConfig | None" = None, allow_thinking: "bool | None" = None, mtp: "MtpConfig | None" = None, n_threads: "int | None" = None, context_shift: "ContextShiftOptions | None" = None) -> "ChatAsync")]
    pub fn new(
        model: ModelOrPath,
        n_ctx: u32,
        system_prompt: Option<&str>,
        template_variables: std::collections::HashMap<String, bool>,
        tools: Vec<Tool>,
        sampler: Option<SamplerConfig>,
        allow_thinking: Option<bool>,
        mtp: Option<MtpConfig>,
        n_threads: Option<u32>,
        context_shift: Option<ContextShiftOptions>,
        py: Python<'_>,
    ) -> PyResult<Self> {
        let nw_model = model.get_inner_model()?;

        // Handle deprecated allow_thinking parameter
        let mut template_vars = template_variables;
        if let Some(allow) = allow_thinking {
            let msg = std::ffi::CString::new(format!(
                "allow_thinking parameter is deprecated. Use template_variables={{\"enable_thinking\": {}}} instead.",
                allow
            )).unwrap();
            PyErr::warn(
                py,
                &py.get_type::<pyo3::exceptions::PyDeprecationWarning>(),
                &msg,
                1,
            )?;
            template_vars.insert("enable_thinking".to_string(), allow);
        }

        let build_result = py.detach(|| {
            let mut builder = nobodywho::chat::ChatBuilder::new(nw_model)
                .with_context_size(n_ctx)
                .with_tools(tools.into_iter().map(|t| t.tool).collect())
                .with_template_variables(template_vars)
                .with_system_prompt(system_prompt);
            if let Some(mtp) = mtp {
                builder = builder.with_mtp(mtp.into());
            }
            if let Some(n_threads) = n_threads {
                builder = builder.with_n_threads(n_threads);
            }
            if let Some(context_shift) = context_shift {
                builder = builder.with_context_shift(context_shift.into());
            }
            // When no sampler is given, leave it unset so the worker falls back
            // to sampling settings embedded in the GGUF (general.sampling.*),
            // and only then to the built-in default.
            if let Some(s) = sampler {
                builder = builder.with_sampler(s.sampler_config);
            }
            builder.build_async()
        });
        let chat_handle = build_result.map_err(err)?;
        Ok(Self {
            chat_handle: Some(chat_handle),
        })
    }

    /// Send a message to the model and get a streaming response asynchronously.
    ///
    /// Args:
    ///     prompt: The user prompt to send (plain text or a multimodal Prompt)
    ///
    /// Resolves after prefilling the context.
    ///
    /// Returns:
    ///     A TokenStreamAsync that yields tokens as they are generated
    ///
    /// Raises:
    ///     ValueError: If prefilling the context fails
    #[pyo3(signature = (prompt: "str | Prompt") -> "TokenStreamAsync")]
    pub async fn ask(&self, prompt: PromptOrText) -> PyResult<TokenStreamAsync> {
        let stream = self
            .handle()
            .ask(prompt.into_prompt())
            .await
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(render_miette(&e)))?;

        Ok(TokenStreamAsync {
            inner: std::sync::Arc::new(tokio::sync::Mutex::new(AsyncStreamInner::Chat(stream))),
        })
    }

    /// Answer a full list of messages, replacing the chat history.
    ///
    /// The list is the entire conversation, used exactly as given. A system message at
    /// the front sets the chat's system prompt; leave it out and the prompt already on
    /// the chat is kept. A later one stays in the history, for the chat template to
    /// render in place. The response is added to the history, and the next `ask()`
    /// continues from there.
    ///
    /// The keyword arguments follow the same rule for the chat's other settings.
    ///
    /// Args:
    ///     messages: List of message dicts, each with a 'role' ('system', 'user',
    ///               'assistant' or 'tool') and a 'content'. A 'tool' message also
    ///               needs the 'name' of the tool it answers. Must not be empty and
    ///               must end in a user or tool message.
    ///     sampler: SamplerConfig to use from this turn on.
    ///     template_variables: Replaces the chat's template variables entirely.
    ///     tools: Tools to use from this turn on. Re-selects the chat template, so
    ///            the turn re-prefills from near token zero. [] removes the tools.
    ///
    /// Returns:
    ///     A TokenStreamAsync that yields tokens as they are generated
    ///
    /// Raises:
    ///     ValueError: If the message format or the conversation shape is invalid,
    ///         or prefilling the context fails
    #[pyo3(signature = (messages: "list[dict]", *, sampler: "SamplerConfig | None" = None, template_variables: "dict[str, bool] | None" = None, tools: "list[Tool] | None" = None) -> "TokenStreamAsync")]
    pub async fn complete(
        &self,
        messages: Py<PyAny>,
        sampler: Option<SamplerConfig>,
        template_variables: Option<std::collections::HashMap<String, bool>>,
        tools: Option<Vec<Tool>>,
    ) -> PyResult<TokenStreamAsync> {
        let messages = Python::attach(|py| {
            pythonize::depythonize(messages.bind(py))
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
        })?;

        let stream = self
            .handle()
            .complete(
                messages,
                py_completion_options(sampler, template_variables, tools),
            )
            .await
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(render_miette(&e)))?;

        Ok(TokenStreamAsync {
            inner: std::sync::Arc::new(tokio::sync::Mutex::new(AsyncStreamInner::Chat(stream))),
        })
    }

    /// Reset the conversation with a new system prompt and tools. Clears all chat history.
    ///
    /// Args:
    ///     system_prompt: New system message to guide the model's behavior
    ///     tools: New list of Tool instances the model can call
    ///
    /// Raises:
    ///     RuntimeError: If reset fails
    pub async fn reset(&self, system_prompt: Option<String>, tools: Vec<Tool>) -> PyResult<()> {
        self.handle()
            .reset_chat(system_prompt, tools.into_iter().map(|t| t.tool).collect())
            .await
            .map_err(err)
    }

    /// Clear the chat history while keeping the system prompt and tools unchanged.
    ///
    /// Raises:
    ///     RuntimeError: If reset fails
    pub async fn reset_history(&self) -> PyResult<()> {
        self.handle().reset_history().await.map_err(err)
    }

    /// DEPRECATED: Use set_template_variable("enable_thinking", value) instead.
    ///
    /// Enable or disable extended reasoning tokens for supported models.
    ///
    /// Args:
    ///     allow_thinking: If True, allows extended reasoning tokens
    ///
    /// Raises:
    ///     ValueError: If the setting cannot be changed
    pub async fn set_allow_thinking(&self, allow_thinking: bool) -> PyResult<()> {
        Python::attach(|py| {
            let msg = std::ffi::CString::new(format!(
                "set_allow_thinking is deprecated. Use set_template_variable(\"enable_thinking\", {}) instead.",
                allow_thinking
            )).unwrap();
            PyErr::warn(
                py,
                &py.get_type::<pyo3::exceptions::PyDeprecationWarning>(),
                &msg,
                1,
            )
        })?;
        self.handle()
            .set_template_variable("enable_thinking".to_string(), allow_thinking)
            .await
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
    }

    /// Set a single template variable.
    ///
    /// Args:
    ///     name: The name of the template variable (e.g., "enable_thinking")
    ///     value: The boolean value for the variable
    ///
    /// Raises:
    ///     RuntimeError: If the variable cannot be set
    pub async fn set_template_variable(&self, name: String, value: bool) -> PyResult<()> {
        self.handle()
            .set_template_variable(name, value)
            .await
            .map_err(err)
    }

    /// Set all template variables, replacing any existing ones.
    ///
    /// Args:
    ///     variables: Dict of template variable names to boolean values
    ///
    /// Raises:
    ///     RuntimeError: If the variables cannot be set
    pub async fn set_template_variables(
        &self,
        variables: std::collections::HashMap<String, bool>,
    ) -> PyResult<()> {
        self.handle()
            .set_template_variables(variables)
            .await
            .map_err(err)
    }

    /// Get all template variables.
    ///
    /// Returns:
    ///     Dict of template variable names to boolean values
    ///
    /// Raises:
    ///     RuntimeError: If the variables cannot be retrieved
    pub async fn get_template_variables(
        &self,
    ) -> PyResult<std::collections::HashMap<String, bool>> {
        self.handle()
            .get_template_variables()
            .await
            .map(|vars| vars.into_iter().collect())
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Get the current chat history as a list of message dictionaries.
    ///
    /// Returns:
    ///     List of message dicts, each with 'role' (str) and 'content' (str) keys.
    ///     Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]
    ///
    /// Raises:
    ///     RuntimeError: If retrieval fails
    #[pyo3(signature = () -> "list[dict]")]
    pub async fn get_chat_history(&self) -> PyResult<Py<PyAny>> {
        let msgs = self
            .handle()
            .get_chat_history()
            .await
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;

        Python::attach(|py| {
            pythonize::pythonize(py, &msgs)
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
                .map(|bound| bound.unbind())
        })
    }

    /// Replace the chat history with a new list of messages.
    ///
    /// Args:
    ///     msgs: List of message dicts, each with 'role' (str) and 'content' (str) keys.
    ///           Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]
    ///
    /// Raises:
    ///     ValueError: If message format is invalid
    ///     RuntimeError: If setting history fails
    #[pyo3(signature = (msgs: "list[dict]") -> "None")]
    pub async fn set_chat_history(&self, msgs: Py<PyAny>) -> PyResult<()> {
        let msgs = Python::attach(|py| {
            let bound_msgs = msgs.bind(py);
            pythonize::depythonize(bound_msgs)
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
        })?;

        self.handle().set_chat_history(msgs).await.map_err(err)
    }

    /// Stop the current text generation immediately.
    ///
    /// This can be used to cancel an in-progress generation if the response is taking too long
    /// or is no longer needed.
    pub async fn stop_generation(&self) {
        self.handle().stop_generation()
    }

    /// Update the list of tools available to the model without resetting chat history.
    ///
    /// Args:
    ///     tools: New list of Tool instances the model can call
    ///
    /// Raises:
    ///     RuntimeError: If updating tools fails
    pub async fn set_tools(&self, tools: Vec<Tool>) -> PyResult<()> {
        self.handle()
            .set_tools(tools.into_iter().map(|t| t.tool).collect())
            .await
            .map_err(err)
    }

    /// Update the system prompt without resetting chat history.
    ///
    /// Args:
    ///     system_prompt: New system message to guide the model's behavior
    ///
    /// Raises:
    ///     RuntimeError: If the system prompt cannot be changed
    pub async fn set_system_prompt(&self, system_prompt: Option<String>) -> PyResult<()> {
        self.handle()
            .set_system_prompt(system_prompt)
            .await
            .map_err(err)
    }

    /// Update how old turns are forgotten when the context is full.
    ///
    /// Args:
    ///     options: New ContextShiftOptions
    ///
    /// Raises:
    ///     RuntimeError: If the options are invalid for this chat's context size
    pub async fn set_context_shift(&self, options: ContextShiftOptions) -> PyResult<()> {
        self.handle()
            .set_context_shift(options.into())
            .await
            .map_err(err)
    }

    /// Update the sampler configuration without resetting chat history.
    ///
    /// Args:
    ///     sampler: New SamplerConfig for token selection
    ///
    /// Raises:
    ///     RuntimeError: If the sampler config cannot be changed
    pub async fn set_sampler_config(&self, sampler: SamplerConfig) -> PyResult<()> {
        self.handle()
            .set_sampler_config(sampler.sampler_config)
            .await
            .map_err(err)
    }

    /// Get the current sampler configuration.
    ///
    /// Returns:
    ///     The current SamplerConfig used for token selection
    ///
    /// Raises:
    ///     RuntimeError: If the sampler config cannot be retrieved
    pub async fn get_sampler_config(&self) -> PyResult<SamplerConfig> {
        self.handle()
            .get_sampler_config()
            .await
            .map(|sampler_config| SamplerConfig { sampler_config })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Get context usage statistics.
    ///
    /// Returns:
    ///     ChatStats with context_size and context_used fields
    #[pyo3(signature = () -> "ChatStats")]
    pub async fn stats(&self) -> PyResult<ChatStats> {
        self.handle()
            .get_stats()
            .await
            .map(|s| ChatStats {
                context_size: s.context_size,
                context_used: s.context_used,
            })
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// MTP draft acceptance rate for the most recent generation, in [0.0, 1.0].
    ///
    /// Resets each generation. None when MTP is disabled or no drafts were proposed.
    ///
    /// Returns:
    ///     Optional[float]
    pub async fn mtp_acceptance_rate(&self) -> PyResult<Option<f32>> {
        self.handle()
            .mtp_acceptance_rate()
            .await
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Get the current system prompt.
    ///
    /// Returns:
    ///     The current system prompt, or None if not set
    ///
    /// Raises:
    ///     RuntimeError: If the system prompt cannot be retrieved
    pub async fn get_system_prompt(&self) -> PyResult<Option<String>> {
        self.handle()
            .get_system_prompt()
            .await
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Tokenize a prompt and return token IDs.
    ///
    /// Text tokens are returned as integers. Media embedding slots (images, audio)
    /// are returned as None — one None per context slot consumed.
    ///
    /// Note: tokenizing a prompt with images requires loading and processing those
    /// images through the projection model, so it is not a free operation.
    ///
    /// Args:
    ///     prompt: The text or multimodal Prompt to tokenize
    ///
    /// Returns:
    ///     list[int | None] — token IDs for text, None for each media embedding slot
    ///
    /// Raises:
    ///     RuntimeError: If tokenization fails
    #[pyo3(signature = (prompt: "str | Prompt") -> "list[int | None]")]
    pub async fn tokenize(&self, prompt: Py<PyAny>) -> PyResult<Vec<Option<i32>>> {
        let nw_prompt = Python::attach(|py| -> PyResult<nobodywho::tokenizer::Prompt> {
            let bound = prompt.bind(py);
            if let Ok(text) = bound.extract::<String>() {
                Ok(nobodywho::tokenizer::Prompt::from(text))
            } else if let Ok(p) = bound.cast::<crate::Prompt>() {
                Ok(p.borrow().prompt.clone())
            } else {
                Err(pyo3::exceptions::PyTypeError::new_err(
                    "prompt must be str or Prompt",
                ))
            }
        })?;
        self.handle()
            .tokenize(nw_prompt)
            .await
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResponseInput {
    Text(String),
    Items(Vec<ResponseInputMessage>),
}

#[derive(Deserialize)]
struct ResponseInputMessage {
    role: String,
    content: ResponseInputContent,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResponseInputContent {
    Text(String),
    Parts(Vec<ResponseInputPart>),
}

#[derive(Deserialize)]
struct ResponseInputPart {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

fn normalize_chat_tool_call(
    call: &serde_json::Value,
    tool_names: &mut HashMap<String, String>,
) -> PyResult<serde_json::Value> {
    let fields = call.as_object().ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err("assistant tool calls must be dictionaries")
    })?;
    let (name, arguments) = if let Some(name) = fields.get("name") {
        (name, fields.get("arguments"))
    } else {
        let function = fields
            .get("function")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err("every tool call needs a function")
            })?;
        (
            function.get("name").unwrap_or(&serde_json::Value::Null),
            function.get("arguments"),
        )
    };
    let name = name.as_str().ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err("every tool call function needs a name")
    })?;
    let arguments = arguments.ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err("every tool call function needs arguments")
    })?;
    let arguments = match arguments {
        serde_json::Value::String(arguments) => {
            serde_json::from_str(arguments).map_err(|error| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "tool call arguments must contain valid JSON: {error}"
                ))
            })?
        }
        arguments => arguments.clone(),
    };
    if let Some(id) = fields.get("id").and_then(serde_json::Value::as_str) {
        tool_names.insert(id.to_string(), name.to_string());
    }
    Ok(serde_json::json!({"name": name, "arguments": arguments}))
}

fn chat_messages_from_python(
    messages: &Bound<'_, PyAny>,
) -> PyResult<Vec<nobodywho::chat::Message>> {
    let value: serde_json::Value = pythonize::depythonize(messages)
        .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
    let items = value.as_array().ok_or_else(|| {
        pyo3::exceptions::PyTypeError::new_err("messages must be a list of dictionaries")
    })?;
    let mut system_parts = Vec::new();
    let mut converted = Vec::with_capacity(items.len());
    let mut tool_names = HashMap::new();
    let mut saw_conversation = false;

    for item in items {
        let role = item
            .get("role")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| pyo3::exceptions::PyValueError::new_err("every message needs a role"))?;
        if matches!(role, "system" | "developer") {
            if saw_conversation {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "system and developer messages must come first",
                ));
            }
            let content = item.get("content").cloned().ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err("system messages need content")
            })?;
            let content: nobodywho::chat::MessageContent = serde_json::from_value(content)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
            if !content.media_parts().is_empty() {
                return Err(pyo3::exceptions::PyValueError::new_err(render_miette(
                    &nobodywho::errors::InvalidHistoryError::MediaInSystemMessage,
                )));
            }
            system_parts.push(content.to_string());
            continue;
        }

        saw_conversation = true;
        let mut item = item.clone();
        let fields = item.as_object_mut().ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err("every message must be a dictionary")
        })?;
        if role == "assistant" {
            if let Some(calls) = fields.get("tool_calls") {
                let calls = calls.as_array().ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err("tool_calls must be a list")
                })?;
                let calls = calls
                    .iter()
                    .map(|call| normalize_chat_tool_call(call, &mut tool_names))
                    .collect::<PyResult<Vec<_>>>()?;
                fields.insert("tool_calls".to_string(), serde_json::Value::Array(calls));
                if fields.get("content").is_none_or(serde_json::Value::is_null) {
                    fields.insert(
                        "content".to_string(),
                        serde_json::Value::String(String::new()),
                    );
                }
            }
        } else if role == "tool" && !fields.contains_key("name") {
            let call_id = fields
                .get("tool_call_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    pyo3::exceptions::PyValueError::new_err(
                        "tool messages need a name or tool_call_id",
                    )
                })?;
            let name = tool_names.get(call_id).ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "tool message refers to unknown tool call: {call_id}"
                ))
            })?;
            fields.insert("name".to_string(), serde_json::Value::String(name.clone()));
        }
        let message = serde_json::from_value(item)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        converted.push(message);
    }

    if !system_parts.is_empty() {
        converted.insert(
            0,
            nobodywho::chat::Message::new_system(system_parts.join("\n\n")),
        );
    }
    Ok(converted)
}

fn response_input_from_python(input: &Bound<'_, PyAny>) -> PyResult<ResponseInput> {
    if let Ok(input) = pythonize::depythonize(input) {
        return Ok(input);
    }

    let items = input.cast::<pyo3::types::PyList>().map_err(|_| {
        pyo3::exceptions::PyTypeError::new_err("input must be a string or list of message items")
    })?;
    let values = items
        .iter()
        .map(|item| {
            if let Ok(message) = item.extract::<PyRef<'_, ResponseOutputMessage>>() {
                return serde_json::to_value(&*message)
                    .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()));
            }
            pythonize::depythonize(&item)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))
        })
        .collect::<PyResult<Vec<serde_json::Value>>>()?;
    serde_json::from_value(serde_json::Value::Array(values))
        .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))
}

fn response_messages_from_python(
    input: &Bound<'_, PyAny>,
    instructions: Option<String>,
) -> PyResult<Vec<nobodywho::chat::Message>> {
    let input = response_input_from_python(input)?;
    let items = match input {
        ResponseInput::Text(text) => vec![ResponseInputMessage {
            role: "user".to_string(),
            content: ResponseInputContent::Text(text),
        }],
        ResponseInput::Items(items) => items,
    };
    let mut system_parts = instructions.into_iter().collect::<Vec<_>>();
    let mut converted = Vec::with_capacity(items.len() + 1);
    let mut saw_conversation = false;

    for item in items {
        let role = item.role;
        let text = match item.content {
            ResponseInputContent::Text(text) => text,
            ResponseInputContent::Parts(parts) => parts
                .into_iter()
                .map(|part| {
                    let supported = match role.as_str() {
                        "assistant" => matches!(part.kind.as_str(), "output_text" | "text"),
                        _ => matches!(part.kind.as_str(), "input_text" | "text"),
                    };
                    supported.then_some(part.text).ok_or_else(|| {
                        pyo3::exceptions::PyValueError::new_err(format!(
                            "unsupported {role} response content type: {}",
                            part.kind
                        ))
                    })
                })
                .collect::<PyResult<String>>()?,
        };
        match role.as_str() {
            "system" | "developer" if !saw_conversation => system_parts.push(text),
            "system" | "developer" => {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "system and developer messages must come first",
                ));
            }
            "user" => {
                saw_conversation = true;
                converted.push(nobodywho::chat::Message::new_user(text));
            }
            "assistant" => {
                saw_conversation = true;
                converted.push(nobodywho::chat::Message::new_assistant(text));
            }
            role => {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "unsupported response input role: {role}"
                )));
            }
        }
    }

    if !system_parts.is_empty() {
        converted.insert(
            0,
            nobodywho::chat::Message::new_system(system_parts.join("\n\n")),
        );
    }
    Ok(converted)
}

fn split_reasoning_content(response: String) -> (String, Option<String>) {
    let mut parser = ReasoningStreamParser::default();
    let mut parsed = parser.push(&response);
    parsed.extend(parser.finish());
    let mut content = String::new();
    let mut reasoning = String::new();
    for (kind, text) in parsed {
        match kind {
            ParsedResponseText::Content => content.push_str(&text),
            ParsedResponseText::Reasoning => reasoning.push_str(&text),
        }
    }
    let reasoning = (!reasoning.is_empty()).then_some(reasoning);
    (content, reasoning)
}

fn completion_usage(usage: nobodywho::chat::CompletionUsage) -> CompletionUsage {
    CompletionUsage {
        prompt_tokens: usage.prompt_tokens,
        completion_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens(),
    }
}

fn response_usage(usage: CompletionUsage) -> ResponseUsage {
    ResponseUsage {
        input_tokens: usage.prompt_tokens,
        output_tokens: usage.completion_tokens,
        total_tokens: usage.total_tokens,
    }
}

fn completion_tool_calls(
    calls: &[nobodywho::tool_calling::ToolCall],
    response_id: &str,
) -> Vec<ChatCompletionToolCall> {
    calls
        .iter()
        .enumerate()
        .map(|(index, call)| ChatCompletionToolCall {
            index,
            id: format!("call-{response_id}-{index}"),
            r#type: "function".to_string(),
            function: ChatCompletionFunction {
                name: call.name.clone(),
                arguments: call.arguments.to_string(),
            },
        })
        .collect()
}

fn compatible_completion_result(
    response: nobodywho::chat::CompletionResponse,
    id: String,
    created: u64,
    model: String,
) -> ChatCompletion {
    let usage = completion_usage(response.usage);
    let finish_reason = response.finish_reason.as_str().to_string();
    let tool_calls = completion_tool_calls(&response.tool_calls, &id);
    let (content, reasoning_content) = split_reasoning_content(response.content);
    let content = if content.is_empty() && !tool_calls.is_empty() {
        None
    } else {
        Some(content)
    };
    ChatCompletion {
        id,
        object: "chat.completion".to_string(),
        created,
        model,
        choices: vec![ChatCompletionChoice {
            index: 0,
            message: ChatCompletionMessage {
                role: "assistant".to_string(),
                content,
                reasoning_content,
                tool_calls,
            },
            finish_reason,
        }],
        usage,
    }
}

fn response_result(completion: ChatCompletion) -> Response {
    let ChatCompletion {
        id,
        created,
        model,
        choices,
        usage,
        ..
    } = completion;
    let choice = choices
        .into_iter()
        .next()
        .expect("completion always has one choice");
    debug_assert!(
        choice.message.tool_calls.is_empty(),
        "responses execute tool calls locally"
    );
    let incomplete = choice.finish_reason == "length";
    let usage = response_usage(usage);
    Response {
        output: vec![ResponseOutputMessage {
            id: format!("msg-{id}"),
            r#type: "message".to_string(),
            status: if incomplete {
                "incomplete"
            } else {
                "completed"
            }
            .to_string(),
            role: "assistant".to_string(),
            content: vec![ResponseOutputText {
                r#type: "output_text".to_string(),
                text: choice.message.content.unwrap_or_default(),
                annotations: Vec::new(),
            }],
        }],
        id,
        object: "response".to_string(),
        created_at: created as f64,
        status: if incomplete {
            "incomplete"
        } else {
            "completed"
        }
        .to_string(),
        model,
        usage,
        error: None,
        incomplete_details: incomplete
            .then(|| HashMap::from([("reason".to_string(), "max_output_tokens".to_string())])),
    }
}

fn completion_identity(prefix: &str) -> (String, u64) {
    let created = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let sequence = COMPLETION_IDS.fetch_add(1, Ordering::Relaxed);
    (format!("{prefix}-{created}-{sequence}"), created)
}

/// Compute the cosine similarity between two vectors.
/// Particularly useful for comparing vectors from an Encoder.
///
/// Args:
///     a: First vector
///     b: Second vector (must have the same length as a)
///
/// Returns:
///     Similarity score between 0.0 and 1.0 (higher means more similar)
///
/// Raises:
///     ValueError: If vectors have different lengths
#[pyfunction]
fn cosine_similarity(a: Vec<f32>, b: Vec<f32>) -> PyResult<f32> {
    if a.len() != b.len() {
        return Err(PyErr::new::<pyo3::exceptions::PyValueError, _>(
            "Vectors must have the same length",
        ));
    }
    Ok(nobodywho::encoder::cosine_similarity(&a, &b))
}

/// Download a model from a remote URL or HuggingFace path and return the local path.
///
/// This is useful when you need to pass custom headers (e.g. for authentication).
/// For unauthenticated downloads, you can pass the path directly to `Chat` or `Model`.
///
/// Args:
///     model_path: Path or URL to a GGUF model file. Accepts a local file path, a `huggingface:` path, or an `https://` URL.
///     headers: Optional dict of HTTP headers to include in the download request (e.g. `{"Authorization": "Bearer hf_..."}`).
///     on_download_progress: Optional callable invoked during downloads with `(downloaded_bytes, total_bytes)`.
///
/// Returns:
///     Local path to the downloaded model file, which can be passed to `Model` or `Chat`.
///
/// Raises:
///     RuntimeError: If the download fails
#[pyfunction]
#[pyo3(signature = (model_path, headers=None, on_download_progress: "typing.Callable[[int, int], None] | None" = None))]
fn download_model(
    model_path: std::path::PathBuf,
    headers: Option<std::collections::HashMap<String, String>>,
    on_download_progress: Option<Py<PyAny>>,
) -> PyResult<std::path::PathBuf> {
    let path_str = model_path.to_str().ok_or_else(|| {
        pyo3::exceptions::PyValueError::new_err(format!(
            "Path contains invalid UTF-8: {}",
            model_path.display()
        ))
    })?;
    let headers_vec: Vec<(String, String)> = headers.unwrap_or_default().into_iter().collect();
    let download = PythonDownloadContext::new();
    let progress = download.resolve_progress(on_download_progress)?;
    download.finish(nobodywho::llm::download_model_cancellable(
        path_str,
        headers_vec,
        progress,
        Some(download.cancellation_callback()),
    ))
}

/// `SamplerConfig` contains the configuration for a token sampler. The mechanism by which
/// NobodyWho will sample a token from the probability distribution, to include in the
/// generation result.
/// A `SamplerConfig` can be constructed either using a preset function from the `SamplerPresets`
/// class, or by manually constructing a sampler chain using the `SamplerBuilder` class.
/// `SamplerConfig` supports serialization to/from JSON via `to_json()` and `from_json()`.
#[pyclass(from_py_object)]
#[derive(Clone, Default)]
pub struct SamplerConfig {
    sampler_config: nobodywho::sampler::SamplerConfig,
}

#[pymethods]
impl SamplerConfig {
    /// Serialize the sampler configuration to a JSON string.
    ///
    /// Returns:
    ///     A JSON string representing this sampler configuration
    ///
    /// Raises:
    ///     RuntimeError: If serialization fails
    pub fn to_json(&self) -> PyResult<String> {
        serde_json::to_string(&self.sampler_config)
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
    }

    /// Deserialize a sampler configuration from a JSON string.
    ///
    /// Args:
    ///     json_str: A JSON string representing a sampler configuration
    ///
    /// Returns:
    ///     A SamplerConfig instance
    ///
    /// Raises:
    ///     ValueError: If the JSON is invalid or doesn't represent a valid sampler configuration
    #[staticmethod]
    pub fn from_json(json_str: &str) -> PyResult<Self> {
        let sampler_config: nobodywho::sampler::SamplerConfig = serde_json::from_str(json_str)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        Ok(Self { sampler_config })
    }

    fn __repr__(&self) -> PyResult<String> {
        self.to_json()
    }
}

/// `SamplerBuilder` is used to manually construct a sampler chain.
/// A sampler chain consists of any number of probability-shifting steps, and a single sampling step.
/// Probability-shifting steps are operations that transform the probability distribution of next
/// tokens, as generated by the model. E.g. the top_k step will zero the probability of all tokens
/// that aren't among the top K most probable (where K is some integer).
/// A sampling step is a final step that selects a single token from the probability distribution
/// that results from applying all of the probability-shifting steps in order.
/// E.g. the `dist` sampling step selects a token with weighted randomness, and the
/// `greedy` sampling step always selects the most probable.
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct SamplerBuilder {
    inner: nobodywho::sampler::SamplerBuilder,
}

impl Default for SamplerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[pymethods]
impl SamplerBuilder {
    /// Create a new SamplerBuilder to construct a custom sampler chain.
    #[new]
    pub fn new() -> Self {
        Self {
            inner: nobodywho::sampler::SamplerBuilder::new(),
        }
    }

    /// Keep only the top K most probable tokens. Typical values: 40-50.
    ///
    /// Args:
    ///     top_k: Number of top tokens to keep
    pub fn top_k(&self, top_k: i32) -> Self {
        shift_step(self.clone(), nobodywho::sampler::ShiftStep::TopK { top_k })
    }

    /// Keep tokens whose cumulative probability is below top_p. Typical values: 0.9-0.95.
    ///
    /// Args:
    ///     top_p: Cumulative probability threshold (0.0 to 1.0)
    ///     min_keep: Minimum number of tokens to always keep
    pub fn top_p(&self, top_p: f32, min_keep: u32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::TopP { top_p, min_keep },
        )
    }

    /// Keep tokens with probability above min_p * (probability of most likely token).
    ///
    /// Args:
    ///     min_p: Minimum relative probability threshold (0.0 to 1.0). Typical: 0.05-0.1.
    ///     min_keep: Minimum number of tokens to always keep
    pub fn min_p(&self, min_p: f32, min_keep: u32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::MinP { min_p, min_keep },
        )
    }

    /// XTC (eXclude Top Choices) sampler that probabilistically excludes high-probability tokens.
    /// This can increase output diversity by sometimes forcing the model to pick less obvious tokens.
    ///
    /// Args:
    ///     xtc_probability: Probability of applying XTC on each token (0.0 to 1.0)
    ///     xtc_threshold: Tokens with probability above this threshold may be excluded (0.0 to 1.0)
    ///     min_keep: Minimum number of tokens to always keep (prevents excluding all tokens)
    pub fn xtc(&self, xtc_probability: f32, xtc_threshold: f32, min_keep: u32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::XTC {
                xtc_probability,
                xtc_threshold,
                min_keep,
            },
        )
    }

    /// Set the RNG seed used by random samplers (`dist`, `mirostat_v1`, `mirostat_v2`, `xtc`).
    /// `greedy` ignores it. If unset, a default seed is used.
    pub fn seed(&self, seed: u32) -> Self {
        SamplerBuilder {
            inner: self.inner.clone().seed(seed),
        }
    }

    /// Typical sampling: keeps tokens close to expected information content.
    ///
    /// Args:
    ///     typ_p: Typical probability mass (0.0 to 1.0). Typical: 0.9.
    ///     min_keep: Minimum number of tokens to always keep
    pub fn typical_p(&self, typ_p: f32, min_keep: u32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::TypicalP { typ_p, min_keep },
        )
    }

    /// Constrain output to a JSON schema.
    ///
    /// Constraining steps always run before the other shift steps, wherever you
    /// chain them: a grammar that runs after truncation can find none of the
    /// surviving candidates valid, which aborts generation.
    ///
    /// Args:
    ///     schema: JSON schema as a dict or a JSON string
    pub fn constrain_with_json_schema(&self, schema: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(SamplerBuilder {
            inner: self
                .inner
                .clone()
                .constrain_with_json_schema(json_schema_to_string(schema)?),
        })
    }

    /// Constrain output to a regular expression.
    ///
    /// Args:
    ///     pattern: Regular expression pattern
    pub fn constrain_with_regex(&self, pattern: String) -> Self {
        SamplerBuilder {
            inner: self.inner.clone().constrain_with_regex(pattern),
        }
    }

    /// Constrain output to a grammar, given as either Lark or GBNF.
    ///
    /// Args:
    ///     grammar: Grammar string in Lark or GBNF syntax
    pub fn constrain_with_grammar(&self, grammar: String) -> Self {
        SamplerBuilder {
            inner: self.inner.clone().constrain_with_grammar(grammar),
        }
    }

    /// Constrain output to a JSON object of any shape. For schema-validated
    /// JSON, use `constrain_with_json_schema()` instead.
    pub fn json(&self) -> Self {
        SamplerBuilder {
            inner: self.inner.clone().json(),
        }
    }

    /// DRY (Don't Repeat Yourself) sampler to reduce repetition.
    ///
    /// Args:
    ///     multiplier: Penalty strength multiplier
    ///     base: Base penalty value
    ///     allowed_length: Maximum allowed repetition length
    ///     penalty_last_n: Number of recent tokens to consider
    ///     seq_breakers: List of strings that break repetition sequences
    pub fn dry(
        &self,
        multiplier: f32,
        base: f32,
        allowed_length: i32,
        penalty_last_n: i32,
        seq_breakers: Vec<String>,
    ) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::DRY {
                multiplier,
                base,
                allowed_length,
                penalty_last_n,
                seq_breakers,
            },
        )
    }

    /// Apply repetition penalties to discourage repeated tokens.
    ///
    /// Args:
    ///     penalty_last_n: Number of recent tokens to penalize (0 = disable)
    ///     penalty_repeat: Base repetition penalty (1.0 = no penalty, >1.0 = penalize)
    ///     penalty_freq: Frequency penalty based on token occurrence count
    ///     penalty_present: Presence penalty for any token that appeared before
    pub fn penalties(
        &self,
        penalty_last_n: i32,
        penalty_repeat: f32,
        penalty_freq: f32,
        penalty_present: f32,
    ) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::Penalties {
                penalty_last_n,
                penalty_repeat,
                penalty_freq,
                penalty_present,
            },
        )
    }

    /// Apply temperature scaling to the probability distribution.
    ///
    /// Args:
    ///     temperature: Temperature value (0.0 = deterministic, 1.0 = unchanged, >1.0 = more random)
    pub fn temperature(&self, temperature: f32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::Temperature { temperature },
        )
    }

    /// Apply dynamic temperature scaling (a.k.a. entropy) described in the paper
    /// <https://arxiv.org/abs/2309.02772>.
    ///
    /// Args:
    ///     temperature: Temperature value (lower = more focused, higher = more random)
    ///     delta: Dynamic temperature range. The final temperature will be in the range of `[temperature - delta; temperature + delta]`.
    ///     exponent: Temperature is calculated as `entropy^exponent` (bounded by the range above)
    pub fn dynamic_temperature(&self, temperature: f32, delta: f32, exponent: f32) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::DynamicTemperature {
                temperature,
                delta,
                exponent,
            },
        )
    }

    /// Top-nσ sampling as described in academic paper "Top-nσ: Not All Logits Are You Need"
    /// <https://arxiv.org/pdf/2411.07641>
    ///
    /// Args:
    ///     n: Number of standard deviations from the mean to include in sampling.
    pub fn top_n_sigma(&self, n: f32) -> Self {
        shift_step(self.clone(), nobodywho::sampler::ShiftStep::TopNSigma { n })
    }

    /// Modify the likelihood of specific tokens.
    ///
    /// Args:
    ///     biases: Mapping from token ID to its bias.
    ///     The bias modifies the likelihood of the token being selected
    ///     (`>0.0` means higher probability of the token being selected).
    ///     Use `-Infinity` to ban a token.
    pub fn logit_bias(&self, biases: HashMap<i32, f32>) -> Self {
        shift_step(
            self.clone(),
            nobodywho::sampler::ShiftStep::LogitBias { biases },
        )
    }

    /// Sample from the probability distribution (weighted random selection).
    ///
    /// Returns:
    ///     A complete SamplerConfig ready to use
    pub fn dist(&self) -> SamplerConfig {
        sample_step(self.clone(), nobodywho::sampler::SampleStep::Dist)
    }

    /// Always select the most probable token (deterministic).
    ///
    /// Returns:
    ///     A complete SamplerConfig ready to use
    pub fn greedy(&self) -> SamplerConfig {
        sample_step(self.clone(), nobodywho::sampler::SampleStep::Greedy)
    }

    /// Use Mirostat v1 algorithm for perplexity-controlled sampling.
    /// Mirostat dynamically adjusts sampling to maintain a target "surprise" level,
    /// producing more coherent output than fixed temperature. Good for long-form generation.
    ///
    /// Args:
    ///     tau: Target perplexity/surprise value (typically 3.0-5.0; lower = more focused)
    ///     eta: Learning rate for perplexity adjustment (typically 0.1)
    ///     m: Number of candidates to consider (typically 100)
    ///
    /// Returns:
    ///     A complete SamplerConfig ready to use
    pub fn mirostat_v1(&self, tau: f32, eta: f32, m: i32) -> SamplerConfig {
        sample_step(
            self.clone(),
            nobodywho::sampler::SampleStep::MirostatV1 { tau, eta, m },
        )
    }

    /// Use Mirostat v2 algorithm for perplexity-controlled sampling.
    /// Mirostat v2 is a simplified version of Mirostat that's often preferred.
    /// It dynamically adjusts sampling to maintain a target "surprise" level.
    ///
    /// Args:
    ///     tau: Target perplexity/surprise value (typically 3.0-5.0; lower = more focused)
    ///     eta: Learning rate for perplexity adjustment (typically 0.1)
    ///
    /// Returns:
    ///     A complete SamplerConfig ready to use
    pub fn mirostat_v2(&self, tau: f32, eta: f32) -> SamplerConfig {
        sample_step(
            self.clone(),
            nobodywho::sampler::SampleStep::MirostatV2 { tau, eta },
        )
    }
}

fn shift_step(builder: SamplerBuilder, step: nobodywho::sampler::ShiftStep) -> SamplerBuilder {
    SamplerBuilder {
        inner: builder.inner.shift(step),
    }
}

fn sample_step(builder: SamplerBuilder, step: nobodywho::sampler::SampleStep) -> SamplerConfig {
    SamplerConfig {
        sampler_config: builder.inner.sample(step),
    }
}

/// A JSON schema given as either a dict or an already-serialized JSON string.
fn json_schema_to_string(schema: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(s) = schema.extract::<String>() {
        return Ok(s);
    }
    schema
        .py()
        .import("json")?
        .call_method1("dumps", (schema,))?
        .extract::<String>()
}

/// `SamplerPresets` is a static class which contains a bunch of functions to easily create a
/// `SamplerConfig` from some pre-defined sampler chain.
/// E.g. `SamplerPresets.temperature(0.8)` will return a `SamplerConfig` with temperature=0.8.
///
/// Every preset builds on `SamplerPresets.default()` and adds its own step on top, replacing
/// the default step of the same kind if there is one. `greedy()` is the exception: it always
/// picks the most probable token, so it needs no steps.
#[pyclass]
pub struct SamplerPresets {}

#[pymethods]
impl SamplerPresets {
    /// Get the default sampler configuration.
    #[staticmethod]
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerConfig::default(),
        }
    }

    /// Create a sampler with the default steps, but top-k overridden.
    ///
    /// Args:
    ///     top_k: Number of top tokens to keep
    #[staticmethod]
    pub fn top_k(top_k: i32) -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::top_k(top_k),
        }
    }

    /// Create a sampler with the default steps, but nucleus (top-p) overridden.
    ///
    /// Args:
    ///     top_p: Cumulative probability threshold (0.0 to 1.0)
    #[staticmethod]
    pub fn top_p(top_p: f32) -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::top_p(top_p),
        }
    }

    /// Create a greedy sampler (always picks most probable token).
    #[staticmethod]
    pub fn greedy() -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::greedy(),
        }
    }

    /// Create a sampler with temperature scaling.
    ///
    /// Args:
    ///     temperature: Temperature value (lower = more focused, higher = more random)
    #[staticmethod]
    pub fn temperature(temperature: f32) -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::temperature(temperature),
        }
    }

    /// Create a DRY sampler preset to reduce repetition.
    #[staticmethod]
    pub fn dry() -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::dry(),
        }
    }

    /// Create a sampler that constrains output to a JSON schema via llguidance.
    ///
    /// Args:
    ///     schema: JSON schema as a dict or a JSON string
    #[staticmethod]
    pub fn constrain_with_json_schema(schema: &Bound<'_, PyAny>) -> PyResult<SamplerConfig> {
        Ok(SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::constrain_with_json_schema(
                json_schema_to_string(schema)?,
            ),
        })
    }

    /// Create a sampler that constrains output to a regular expression via llguidance.
    ///
    /// Args:
    ///     pattern: Regular expression pattern
    #[staticmethod]
    pub fn constrain_with_regex(pattern: String) -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::constrain_with_regex(pattern),
        }
    }

    /// Create a sampler that constrains output using a Lark grammar via llguidance.
    ///
    /// Args:
    ///     grammar: Lark grammar string
    #[staticmethod]
    pub fn constrain_with_grammar(grammar: String) -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::constrain_with_grammar(grammar),
        }
    }

    /// Create a sampler that constrains output to a JSON object of any shape.
    ///
    /// For schema-validated JSON, use `constrain_with_json_schema()` instead.
    #[staticmethod]
    #[allow(deprecated)]
    pub fn json() -> SamplerConfig {
        SamplerConfig {
            sampler_config: nobodywho::sampler::SamplerPresets::json(),
        }
    }
}

/// A `Tool` is a wrapped python function, that can be passed as a tool for the model to call.
/// `Tool`s are constructed using the `@tool` decorator.
#[pyclass(from_py_object)]
pub struct Tool {
    tool: nobodywho::tool_calling::Tool,
    pyfunc: Py<PyAny>,
}

impl Clone for Tool {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            tool: self.tool.clone(),
            pyfunc: self.pyfunc.clone_ref(py),
        })
    }
}

#[pymethods]
impl Tool {
    #[pyo3(signature = (*args, **kwargs) -> "T")]
    fn __call__(
        &self,
        args: &Bound<pyo3::types::PyTuple>,
        kwargs: Option<&Bound<pyo3::types::PyDict>>,
        py: Python,
    ) -> PyResult<Py<PyAny>> {
        self.pyfunc.call(py, args, kwargs)
    }
}

/// A device for model selection: this one (`detect_device()`), or an idle one described for a
/// what-if (`Device(...)`), with memory bandwidths from nobodywho's chip table.
///
/// Args:
///     ram_gib: Total RAM in GiB.
///     accelerator: What runs the model: "metal" (Apple silicon), "discrete_gpu",
///         "integrated_gpu" or "cpu".
///     gpu_name: The GPU's name as llama.cpp reports it, e.g. "NVIDIA GeForce RTX 4060 Laptop GPU"
///         or "Apple M4". Used to look up its memory bandwidth.
///     cpu_name: The CPU's name, e.g. "AMD Ryzen AI 7 350". Used to look up the RAM's bandwidth.
///     vram_gib: A discrete GPU's free VRAM in GiB. Ignored for other accelerators.
///     gpu_memory_gib: For "metal" or "integrated_gpu", the RAM in GiB the GPU may use, e.g. Metal's
///         `recommendedMaxWorkingSetSize` (`detect_device()` reads it). Without it, the model may
///         use 80% of the RAM.
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Device {
    inner: nobodywho::model_selection::Device,
}

#[pymethods]
impl Device {
    #[new]
    #[pyo3(signature = (ram_gib, accelerator = "cpu", gpu_name = None, cpu_name = "unknown CPU", vram_gib = 0.0, gpu_memory_gib = None))]
    fn new(
        ram_gib: f64,
        accelerator: &str,
        gpu_name: Option<String>,
        cpu_name: &str,
        vram_gib: f64,
        gpu_memory_gib: Option<f64>,
    ) -> PyResult<Self> {
        use nobodywho::model_selection::Accelerator;
        let accelerator = match accelerator {
            "metal" => Accelerator::Metal,
            "discrete_gpu" => Accelerator::DiscreteGpu,
            "integrated_gpu" => Accelerator::IntegratedGpu,
            "cpu" => Accelerator::Cpu,
            other => {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "accelerator must be 'metal', 'discrete_gpu', 'integrated_gpu' or 'cpu', got {other:?}"
                )));
            }
        };
        let gib = |g: f64| (g * (1u64 << 30) as f64) as u64;
        let mut inner = nobodywho::model_selection::Device::describe(
            accelerator,
            gpu_name,
            cpu_name.to_string(),
            gib(ram_gib),
            gib(vram_gib),
        );
        if matches!(accelerator, Accelerator::Metal | Accelerator::IntegratedGpu) {
            inner.ram_cap = gpu_memory_gib.map(gib);
        }
        Ok(Self { inner })
    }

    fn __repr__(&self) -> String {
        format!("Device({})", self.inner.summary())
    }
}

/// Detect this device as model selection sees it.
#[pyfunction]
#[pyo3(signature = (use_gpu = true) -> "Device")]
fn detect_device(use_gpu: bool) -> PyResult<Device> {
    nobodywho::model_selection::Device::detect(use_gpu)
        .map(|inner| Device { inner })
        .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))
}

/// The model `pick_model` selected, with what decided it.
#[pyclass(get_all)]
pub struct Selection {
    /// The candidate's name, e.g. "Qwen3.5-9B-Q4_K_M".
    pub name: String,
    /// Pass this to `Model(...)`; it is downloaded on first use.
    pub model_path: String,
    /// nobodywho's quality score, 0-100.
    pub quality: f64,
    /// The context size to create chats with: what the memory budget holds, up to `max_ctx` and
    /// the model's trained length.
    pub n_ctx: u32,
    pub predicted_decode_tok_s: f64,
    /// Memory at `min_ctx`, in GiB.
    pub memory_gib: f64,
    /// Where the model runs, e.g. "on the GPU, 5.6 GiB of it in RAM".
    pub placement: String,
    /// The prediction uses a default bandwidth, because a chip isn't in nobodywho's table.
    pub speed_guessed: bool,
    /// Why this model: the budget, the prediction, and the smarter models that were rejected.
    pub reason: String,
    /// VRAM `load()` leaves free, beyond its usual margin.
    pub vram_reserve_bytes: u64,
    /// Whether the pick may use the GPU; `load()` does the same.
    pub use_gpu: bool,
}

#[pymethods]
impl Selection {
    /// Load the selected model (downloading it on first use), with room on the GPU for `n_ctx`.
    #[pyo3(signature = (on_download_progress: "typing.Callable[[int, int], None] | None" = None) -> "Model")]
    fn load(&self, on_download_progress: Option<Py<PyAny>>) -> PyResult<Model> {
        Model::load(
            &self.model_path,
            self.use_gpu,
            None,
            None,
            on_download_progress,
            nobodywho::memory::OffloadFit {
                n_ctx: self.n_ctx,
                vram_reserve_bytes: self.vram_reserve_bytes,
            },
        )
    }

    fn __repr__(&self) -> String {
        format!(
            "Selection(name={:?}, n_ctx={}, predicted_decode_tok_s={:.1}, placement={:?})",
            self.name, self.n_ctx, self.predicted_decode_tok_s, self.placement
        )
    }
}

/// Pick a model for this device (or for `device`): among those that fit the memory budget at
/// `min_ctx` and are predicted to decode at least `min_decode_tok_s`, the fastest of those within
/// 2 quality points (our scores' noise) of the smartest.
///
/// The RAM budget counts from the device's total RAM, not from what is free right now, so on a
/// desktop the pick doesn't change with what else is open. A discrete GPU's free VRAM comes on
/// top. The context grows into what is left of the memory the model is in (RAM only up to what
/// is free now). A model that spills from VRAM to RAM grows its context while it keeps 90% of
/// its speed at `min_ctx` (and the floor). The predicted speed is with the offload fitted for
/// that context, for a short conversation.
///
/// Args:
///     min_decode_tok_s: Decode speed the model must reach, in tokens per second.
///     min_ctx: The smallest context the app works with. The rest of the budget grows it.
///     max_ctx: The largest context to plan for, by default 32768: the cache is allocated when
///         a chat is created, and longer contexts are slow to fill. None for the model's trained
///         length. At least `min_ctx`.
///     reserve_bytes: RAM to leave for the OS and other apps; the device's own limit (on a Mac,
///         Metal's working-set limit) still applies. By default that limit alone, or without one
///         a fifth of the RAM.
///     vram_reserve_bytes: VRAM to leave free on a discrete GPU, e.g. for a game's rendering,
///         beyond the 0.5 GiB per GPU loading keeps. `selection.load()` keeps it too.
///     use_gpu: Pick and load for the GPU. Defaults to True. With `device`, it only affects loading.
///     device: A `Device` to pick for instead of this one (a what-if).
///
/// Returns:
///     A `Selection`. Load it with `selection.load()`, and create chats with
///     `n_ctx=selection.n_ctx`.
///
/// Raises:
///     RuntimeError: If no model meets the constraints; the message says why each was rejected.
///     ValueError: If a constraint is invalid.
#[pyfunction]
#[pyo3(signature = (min_decode_tok_s = 20.0, min_ctx = 4096, max_ctx = Some(32768), reserve_bytes = None, vram_reserve_bytes = 0, use_gpu = true, device = None) -> "Selection")]
fn pick_model(
    min_decode_tok_s: f64,
    min_ctx: u32,
    max_ctx: Option<u32>,
    reserve_bytes: Option<u64>,
    vram_reserve_bytes: u64,
    use_gpu: bool,
    device: Option<Device>,
) -> PyResult<Selection> {
    use nobodywho::model_selection as ms;
    // The signature's literal default, so the stubs show it.
    const _: () = assert!(ms::DEFAULT_MAX_CTX == 32768);
    let constraints = ms::Constraints {
        min_ctx,
        max_ctx,
        min_decode_tok_s,
        reserve_bytes,
        vram_reserve_bytes,
    };
    let result = match device {
        Some(d) => ms::select_model(&constraints, &d.inner),
        None => ms::select_model_here(&constraints, use_gpu),
    };
    let s = result.map_err(|e| match e {
        ms::SelectionError::InvalidConstraint(_) => {
            pyo3::exceptions::PyValueError::new_err(e.to_string())
        }
        _ => pyo3::exceptions::PyRuntimeError::new_err(e.to_string()),
    })?;
    Ok(Selection {
        name: s.name.to_string(),
        model_path: s.model_path.to_string(),
        quality: s.quality,
        n_ctx: s.n_ctx,
        predicted_decode_tok_s: s.predicted_decode_tok_s,
        memory_gib: s.memory_gib,
        placement: s.placement,
        speed_guessed: s.speed_guessed,
        reason: s.reason,
        vram_reserve_bytes: s.vram_reserve_bytes,
        use_gpu,
    })
}

/// Context usage statistics returned by `Chat.stats()` and `ChatAsync.stats()`.
#[pyclass(get_all)]
pub struct ChatStats {
    /// The maximum number of tokens the context window can hold.
    pub context_size: u32,
    /// The number of tokens currently used in the context (KV cache position).
    pub context_used: u32,
}

#[pymethods]
impl ChatStats {
    fn __repr__(&self) -> String {
        format!(
            "ChatStats(context_size={}, context_used={})",
            self.context_size, self.context_used
        )
    }
}

/// A `Text` prompt part, used to build multimodal `Prompt`s.
///
/// Example:
///     prompt = Prompt([Text("Describe this"), Image("./img.jpg")])
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Text {
    text: String,
}

#[pymethods]
impl Text {
    #[new]
    pub fn new(text: String) -> Self {
        Self { text }
    }

    #[getter]
    pub fn text(&self) -> String {
        self.text.clone()
    }

    fn __repr__(&self) -> String {
        format!("Text({:?})", self.text)
    }
}

/// An `Image` prompt part, used to build multimodal `Prompt`s.
///
/// Example:
///     prompt = Prompt([Text("Describe this"), Image("./img.jpg")])
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Image {
    path: String,
}

#[pymethods]
impl Image {
    #[new]
    #[pyo3(signature = (path: "os.PathLike | str") -> "Image")]
    pub fn new(path: std::path::PathBuf) -> PyResult<Self> {
        let path_str = path.to_str().ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "Path contains invalid UTF-8: {}",
                path.display()
            ))
        })?;
        Ok(Self {
            path: path_str.to_string(),
        })
    }

    #[getter]
    pub fn path(&self) -> String {
        self.path.clone()
    }

    fn __repr__(&self) -> String {
        format!("Image({:?})", self.path)
    }
}

/// An `Audio` prompt part, used to build multimodal `Prompt`s.
///
/// Example:
///     prompt = Prompt([Text("Transcribe this:"), Audio("./clip.wav")])
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Audio {
    path: String,
}

#[pymethods]
impl Audio {
    #[new]
    #[pyo3(signature = (path: "os.PathLike | str") -> "Audio")]
    pub fn new(path: std::path::PathBuf) -> PyResult<Self> {
        let path_str = path.to_str().ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "Path contains invalid UTF-8: {}",
                path.display()
            ))
        })?;
        Ok(Self {
            path: path_str.to_string(),
        })
    }

    #[getter]
    pub fn path(&self) -> String {
        self.path.clone()
    }

    fn __repr__(&self) -> String {
        format!("Audio({:?})", self.path)
    }
}

/// A multimodal prompt consisting of interleaved `Text`, `Image`, and `Audio` parts.
///
/// Example:
///     prompt = Prompt([Text("Tell me what's in the image"), Image("./img.jpg")])
///     prompt = Prompt.from_json({"role": "user", "content": "Hello"})
#[pyclass(from_py_object)]
#[derive(Clone)]
pub struct Prompt {
    prompt: nobodywho::tokenizer::Prompt,
}

#[pymethods]
impl Prompt {
    #[new]
    #[pyo3(signature = (parts: "list[Text | Image | Audio]" = Vec::<Py<PyAny>>::new()) -> "Prompt")]
    pub fn new(parts: Vec<Py<PyAny>>, py: Python) -> PyResult<Self> {
        let mut core_parts = Vec::new();

        for part in parts {
            let part = part.bind(py);

            if let Ok(text_part) = part.extract::<Bound<Text>>() {
                core_parts.push(nobodywho::tokenizer::PromptPart::text(
                    text_part.borrow().text.clone(),
                ));
                continue;
            }

            if let Ok(image_part) = part.extract::<Bound<Image>>() {
                core_parts.push(nobodywho::tokenizer::PromptPart::image(
                    image_part.borrow().path.clone(),
                ));
                continue;
            }

            if let Ok(audio_part) = part.extract::<Bound<Audio>>() {
                core_parts.push(nobodywho::tokenizer::PromptPart::audio(
                    audio_part.borrow().path.clone(),
                ));
                continue;
            }

            return Err(pyo3::exceptions::PyTypeError::new_err(
                "Prompt parts must be Text(...), Image(...), or Audio(...)",
            ));
        }

        Ok(Self {
            prompt: nobodywho::tokenizer::Prompt::parts(core_parts),
        })
    }

    #[staticmethod]
    #[pyo3(signature = (data: "object") -> "Prompt")]
    pub fn from_json(py: Python<'_>, data: Py<PyAny>) -> PyResult<Self> {
        let json_module = py.import("json")?;
        let json_str: String = json_module
            .call_method1("dumps", (data.bind(py),))?
            .extract()?;
        let value: serde_json::Value = serde_json::from_str(&json_str)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
        Ok(Self {
            prompt: nobodywho::tokenizer::Prompt::from_json(value),
        })
    }
}

/// Internal helper: accept either plain text or a `Prompt`.
#[derive(FromPyObject)]
pub enum PromptOrText {
    PromptObj(Prompt),
    Text(String),
}

impl PromptOrText {
    fn into_prompt(self) -> nobodywho::tokenizer::Prompt {
        match self {
            Self::Text(text) => nobodywho::tokenizer::Prompt::text(text),
            Self::PromptObj(prompt_obj) => prompt_obj.prompt,
        }
    }
}

/// Decorator to convert a Python function into a Chat-compatible Tool instance.
///
/// The decorated function will be callable by the model during chat. The model sees the
/// function's name, description, and parameter types/descriptions to decide when to call it.
///
/// Both synchronous and asynchronous functions are supported. Async functions are executed
/// synchronously when called by the model.
///
/// Args:
///     description: A description of what the tool does (shown to the model)
///     params: Optional dict mapping parameter names to their descriptions (shown to the model)
///
/// Returns:
///     A decorator that transforms a function into a Tool instance
///
/// Examples:
///     @tool("Get the current weather for a city", params={"city": "The city name"})
///     def get_weather(city: str) -> str:
///         return f"Weather in {city}: sunny"
///
///     @tool("Fetch data from a URL", params={"url": "The URL to fetch"})
///     async def fetch_url(url: str) -> str:
///         import aiohttp
///         async with aiohttp.ClientSession() as session:
///             async with session.get(url) as response:
///                 return await response.text()
///
/// Note:
///     All function parameters must have type hints. The function should return a string.
///     Async functions (defined with 'async def') are automatically detected and handled.
#[pyfunction(signature = (description: "str", params: "dict[str, str] | None" = None) -> "typing.Callable[[typing.Callable[..., T]], Tool]")]
fn tool<'a>(
    description: String,
    params: Option<Py<pyo3::types::PyDict>>,
    py: Python<'a>,
) -> PyResult<Bound<'a, pyo3::types::PyCFunction>> {
    // extract hashmap from parameter descriptions, default to empty hashmap
    let params: std::collections::HashMap<String, String> = match params {
        Some(pd) => pd.extract(py)?,
        None => std::collections::HashMap::new(),
    };

    // the decorator returned when calling @tool(...)
    // a function that takes the native-python function and returns a callable `Tool` object
    let function_to_tool = move |args: &Bound<pyo3::types::PyTuple>,
                                 _kwargs: Option<&Bound<pyo3::types::PyDict>>|
          -> PyResult<Tool> {
        Python::attach(|py| {
            // extract the function from *args
            let fun: Py<PyAny> = args.get_item(0)?.extract()?;

            // get the name of the function
            let name = fun.getattr(py, "__name__")?.extract::<String>(py)?;

            // detect if function is async
            let inspect = PyModule::import(py, "inspect")?;
            let is_async = inspect
                .getattr("iscoroutinefunction")?
                .call1((&fun,))?
                .extract::<bool>()?;

            // generate json schema from function type annotations
            let json_schema = python_func_json_schema(py, &fun, &params)?;
            let decode_schema = json_schema.clone();

            let fun_clone = fun.clone_ref(py);

            // wrap the passed function in a json -> String function
            let wrapped_function = move |json: serde_json::Value| {
                Python::attach(|py| {
                    // construct kwargs to call the function with
                    let kwargs = match json_to_kwargs(py, json, decode_schema.to_owned()) {
                        Ok(kwargs) => kwargs,
                        Err(e) => return format!("ERROR: Failed to convert arguments: {e}"),
                    };

                    let py_result = if is_async {
                        let coroutine = match fun.call(py, (), Some(&kwargs)) {
                            Ok(coro) => coro,
                            Err(e) => return format!("ERROR: {e}"),
                        };

                        // Use Python's asyncio.run() to execute the coroutine
                        let asyncio = match py.import("asyncio") {
                            Ok(module) => module,
                            Err(e) => return format!("ERROR: Failed to import asyncio: {e}"),
                        };

                        asyncio.call_method1("run", (coroutine,)).map(|r| r.into())
                    } else {
                        fun.call(py, (), Some(&kwargs))
                    };

                    // extract a string from the result
                    // return an error string to the LLM if anything fails
                    match py_result.and_then(|r| r.extract::<String>(py)) {
                        Ok(s) => s,
                        Err(e) => format!("ERROR: {e}"),
                    }
                })
            };

            let tool = nobodywho::tool_calling::Tool::new(
                name,
                description.clone(),
                json_schema,
                std::sync::Arc::new(wrapped_function),
            );

            Ok(Tool {
                tool,
                pyfunc: fun_clone,
            })
        })
    };

    pyo3::types::PyCFunction::new_closure(py, None, None, function_to_tool)
}

/// Create a built-in tool that lets the LLM run sandboxed Python code.
///
/// The model can call this tool to execute self-contained Python snippets via the Monty
/// interpreter. No filesystem, network, or environment variable access is allowed unless
/// explicitly passed as a hardcoded value.
///
/// Args:
///     max_duration: Maximum wall-clock seconds the snippet may run. Defaults to no limit.
///     max_memory:   Maximum bytes of memory the snippet may allocate. Defaults to no limit.
///     max_recursion_depth: Maximum call-stack depth. Defaults to no limit.
///
/// Returns:
///     A Tool instance ready to pass to Chat or ChatAsync.
#[pyfunction]
#[pyo3(signature = (max_duration = None, max_memory = None, max_recursion_depth = None))]
fn python_tool(
    max_duration: Option<u64>,
    max_memory: Option<usize>,
    max_recursion_depth: Option<usize>,
    py: Python,
) -> PyResult<Tool> {
    let core_tool = nobodywho::tool_calling::Tool::python(
        max_duration.map(Duration::from_secs),
        max_memory,
        max_recursion_depth,
    );

    // Build a Python-callable wrapper so Tool.__call__(code="...") works too.
    let tool_fn = core_tool.function.clone();
    let pyfunc = pyo3::types::PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<pyo3::types::PyTuple>,
              kwargs: Option<&Bound<pyo3::types::PyDict>>|
              -> PyResult<String> {
            // Accept code as a positional or keyword argument.
            let code: String = if let Some(kw) = &kwargs {
                if let Ok(Some(val)) = kw.get_item("code") {
                    val.extract()?
                } else if !args.is_empty() {
                    args.get_item(0)?.extract()?
                } else {
                    return Err(pyo3::exceptions::PyTypeError::new_err(
                        "python_tool requires a 'code' argument",
                    ));
                }
            } else if !args.is_empty() {
                args.get_item(0)?.extract()?
            } else {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "python_tool requires a 'code' argument",
                ));
            };

            Ok(tool_fn(serde_json::json!({ "code": code })))
        },
    )?;

    Ok(Tool {
        tool: core_tool,
        pyfunc: pyfunc.into(),
    })
}

/// Create a bash interpreter tool that the LLM can use to run bash snippets.
///
/// Args:
///     max_commands: Maximum number of commands the snippet may execute. Defaults to no limit.
///
/// Returns:
///     A Tool instance ready to pass to Chat or ChatAsync.
#[pyfunction]
#[pyo3(signature = (max_commands = None))]
fn bash_tool(max_commands: Option<usize>, py: Python) -> PyResult<Tool> {
    let core_tool = nobodywho::tool_calling::Tool::bash(max_commands);

    let tool_fn = core_tool.function.clone();
    let pyfunc = pyo3::types::PyCFunction::new_closure(
        py,
        None,
        None,
        move |args: &Bound<pyo3::types::PyTuple>,
              kwargs: Option<&Bound<pyo3::types::PyDict>>|
              -> PyResult<String> {
            let commands: String = if let Some(kw) = &kwargs {
                if let Ok(Some(val)) = kw.get_item("commands") {
                    val.extract()?
                } else if !args.is_empty() {
                    args.get_item(0)?.extract()?
                } else {
                    return Err(pyo3::exceptions::PyTypeError::new_err(
                        "bash_tool requires a 'commands' argument",
                    ));
                }
            } else if !args.is_empty() {
                args.get_item(0)?.extract()?
            } else {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "bash_tool requires a 'commands' argument",
                ));
            };

            Ok(tool_fn(serde_json::json!({ "commands": commands })))
        },
    )?;

    Ok(Tool {
        tool: core_tool,
        pyfunc: pyfunc.into(),
    })
}

// takes a python function (assumes static types), and returns a json schema for that function
fn python_func_json_schema(
    py: Python,
    fun: &Py<PyAny>,
    param_descriptions: &std::collections::HashMap<String, String>,
) -> PyResult<serde_json::Value> {
    // import inspect (from stdlib)
    let inspect = PyModule::import(py, "inspect")?;

    // call `inspect.getfullargspec`
    // (not sure when getfullargspec was first added- but it *is* in 3.4 and later)
    let getfullargspec = inspect.getattr("getfullargspec")?;
    let argspec = getfullargspec.call((fun,), None)?;
    let annotations = argspec
        .getattr("annotations")?
        .extract::<std::collections::HashMap<String, Bound<pyo3::types::PyAny>>>()?;
    let args = argspec.getattr("args")?.extract::<Vec<String>>()?;

    // check that all arguments are annotated
    if let Some(missing_arg) = args.iter().find(|arg| !annotations.contains_key(*arg)) {
        return Err(pyo3::exceptions::PyTypeError::new_err(format!(
            "ERROR: Parameter '{missing_arg}' is missing a type hint. NobodyWho requires all tool function parameters to have static type hints. E.g.: `{missing_arg}: str`"
        )));
    }

    // check that return type is `str`
    // the intent of this is to force people to consider how to convert to string
    if annotations
        .get("return")
        .map(|t| t.getattr("__name__").map(|n| n.to_string()))
        .transpose()?
        != Some("str".to_string())
    {
        tracing::warn!(
            "Return type of this tool should be `str`. Anything else will be cast to string, which might lead to unexpected results. It's recommended that you add a return type annotation to the tool: `-> str:`"
        );
    }

    // check that names of parameter descriptions correspond to names of actual function arguments
    if let Some(invalid_param) = param_descriptions
        .keys()
        .find(|param| !args.contains(param))
    {
        return Err(pyo3::exceptions::PyTypeError::new_err(format!(
            "ERROR: Parameter description provided for '{invalid_param}' but function has no such parameter. Available parameters: [{}]",
            args.join(", ")
        )));
    }

    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();

    for (key, value) in annotations {
        if key == "return" {
            continue;
        }

        let type_name = if value.getattr("__args__").is_ok() {
            // It's a GenericAlias (list[int], dict[str, int], etc.)
            // Use str() to get the full representation
            value.str()?.extract::<String>()?
        } else if let Ok(name) = value.getattr("__name__") {
            // Simple type like `int`, `str`, `bool`
            name.extract::<String>()?
        } else {
            // Fallback
            value.str()?.extract::<String>()?
        };

        let mut property = match parse::type_parser(type_name.as_str()) {
            Ok((_s, value)) => value,
            Err(_) => {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "ERROR: Tool function contains an unsupported type hint: {type_name}"
                )));
            }
        };

        // Add description if available
        if let Some(description) = param_descriptions.get(&key) {
            if let serde_json::Value::Object(ref mut obj) = property {
                obj.insert("description".to_string(), serde_json::json!(description));
            }
        }

        // add to json schema properties
        properties.insert(key.clone(), property);

        // add to list of required keys for object
        // TODO: allow optional parameters for params that have a default argument
        required.push(key);
    }

    // assemble the complete json schema for an arguments object
    let kwargs_schema = serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required
    });

    Ok(kwargs_schema)
}

// takes a sede_json::value, assumed to be an object, and returns a PyDict
fn json_to_kwargs(
    py: Python,
    json: serde_json::Value,
    json_schema: serde_json::Value,
) -> PyResult<Bound<pyo3::types::PyDict>> {
    let py_dict = pyo3::types::PyDict::new(py);

    match json {
        serde_json::Value::Object(obj) => {
            for (k, v) in obj {
                let obj_schema = match json_schema.get("properties") {
                    Some(props) => match props.get(k.clone()) {
                        Some(obj_schema) => obj_schema,
                        None => {
                            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                                "jsonschema does not contain schema for parameter: {}",
                                k.clone()
                            )));
                        }
                    },
                    None => {
                        return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                            "jsonschema is constructed incorrectly :{}",
                            json_schema
                        )));
                    }
                };
                let value_py = json_value_to_py(py, &v, obj_schema)?;
                py_dict.set_item(k, value_py)?;
            }
            Ok(py_dict)
        }
        _ =>
        // it's not an object. fail hard.
        // this branch should be impossible to hit.
        {
            Err(pyo3::exceptions::PyValueError::new_err(
                "Tool was passed some json that wasn't an object. It must be an object.",
            ))
        }
    }
}

// Helper function to convert serde_json::Value to PyObject
fn json_value_to_py<'py>(
    py: Python<'py>,
    value: &serde_json::Value,
    obj_schema: &serde_json::Value,
) -> PyResult<Py<PyAny>> {
    let obj_type = match obj_schema.get("type") {
        Some(serde_json::Value::String(obj_type)) => obj_type,
        _ => {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "jsonschema does not contain type:{}",
                obj_schema
            )));
        }
    };

    match value {
        serde_json::Value::Null => Ok(py.None()),
        serde_json::Value::Bool(b) => Ok(pyo3::types::PyBool::new(py, *b).to_owned().into()),
        serde_json::Value::Number(n) => {
            if obj_type == "number" {
                if let Some(f) = n.as_f64() {
                    Ok(pyo3::types::PyFloat::new(py, f).into())
                } else {
                    Err(pyo3::exceptions::PyValueError::new_err("Invalid number"))
                }
            } else if let Some(i) = n.as_i128() {
                Ok(pyo3::types::PyInt::new(py, i).into())
            } else if let Some(i) = n.as_u128() {
                Ok(pyo3::types::PyInt::new(py, i).into())
            } else {
                Err(pyo3::exceptions::PyValueError::new_err("Invalid number"))
            }
        }
        serde_json::Value::String(s) => Ok(pyo3::types::PyString::new(py, s).into()),
        serde_json::Value::Array(arr) => {
            let item_schema = match obj_schema.get("items") {
                Some(item_schema) => item_schema,
                _ => {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "jsonschema does not contain items schema for array:{}",
                        obj_schema
                    )));
                }
            };
            let py_items: PyResult<Vec<_>> = arr
                .iter()
                .map(|v| json_value_to_py(py, v, item_schema))
                .collect();
            // Array is actually tuple
            if let Some(serde_json::Value::Array(prefix_items)) = obj_schema.get("prefixItems") {
                let py_items: PyResult<Vec<_>> = arr
                    .iter()
                    .zip(prefix_items.iter())
                    .map(|(v, schema)| json_value_to_py(py, v, schema))
                    .collect();
                let pytuple = pyo3::types::PyTuple::new(py, py_items?);
                match pytuple {
                    Ok(tuple) => Ok(tuple.into()),
                    Err(_) => Err(pyo3::exceptions::PyValueError::new_err(
                        "Could not convert tuple",
                    )),
                }
            // Array is actually a set
            } else if obj_schema.get("uniqueItems").is_some() {
                let pyset = pyo3::types::PySet::new(py, py_items?);
                match pyset {
                    Ok(set) => Ok(set.into()),
                    Err(_) => Err(pyo3::exceptions::PyValueError::new_err("Invalid number")),
                }
            // Array is a list
            } else {
                let pylist = pyo3::types::PyList::new(py, py_items?);
                match pylist {
                    Ok(list) => Ok(list.into()),
                    Err(_) => Err(pyo3::exceptions::PyValueError::new_err("Invalid number")),
                }
            }
        }
        serde_json::Value::Object(obj) => {
            let py_dict = pyo3::types::PyDict::new(py);
            let additional_prop_schema = match obj_schema.get("additionalProperties") {
                Some(item_schema) => item_schema,
                _ => {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "jsonschema does not contain additionalProperties schema for map:{}",
                        obj_schema
                    )));
                }
            };
            for (k, v) in obj {
                let value_py = json_value_to_py(py, v, additional_prop_schema)?;
                py_dict.set_item(k, value_py)?;
            }
            Ok(py_dict.into())
        }
    }
}

/// Returns every cached .gguf model paired with its byte size.
///
/// Returns:
///     list[tuple[str, int]]: each entry is (absolute path, size in bytes).
///
/// Raises:
///     RuntimeError: If the cache directory cannot be read
#[pyfunction]
fn get_cached_models() -> PyResult<Vec<(String, usize)>> {
    nobodywho::llm::get_cached_models()
        .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?
        .into_iter()
        .map(|(path, size)| Ok((path.to_string_lossy().into_owned(), size)))
        .collect()
}

#[cfg(test)]
mod completion_tests {
    use super::{
        ParsedResponseText, ReasoningStreamParser, response_messages_from_python,
        split_reasoning_content,
    };
    use pyo3::types::PyString;

    #[test]
    fn splits_reasoning_across_stream_tokens() {
        let mut parser = ReasoningStreamParser::default();
        let mut parsed = parser.push("answer<th");
        parsed.extend(parser.push("ink>plan</thi"));
        parsed.extend(parser.push("nk>done"));
        parsed.extend(parser.finish());

        assert_eq!(
            parsed,
            vec![
                (ParsedResponseText::Content, "answer".to_string()),
                (ParsedResponseText::Reasoning, "plan".to_string()),
                (ParsedResponseText::Content, "done".to_string()),
            ]
        );
    }

    #[test]
    fn splits_buffered_reasoning() {
        assert_eq!(
            split_reasoning_content("<think>plan</think>answer".to_string()),
            ("answer".to_string(), Some("plan".to_string()))
        );
    }

    #[test]
    fn response_instructions_become_system_message() {
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
            let input = PyString::new(py, "Hello");
            let messages =
                response_messages_from_python(input.as_any(), Some("You are concise.".to_string()))
                    .unwrap();

            assert!(matches!(
                messages.as_slice(),
                [
                    nobodywho::chat::Message::System { .. },
                    nobodywho::chat::Message::User { .. }
                ]
            ));
            assert_eq!(messages[0].content(), "You are concise.");
            assert_eq!(messages[1].content(), "Hello");
        });
    }
}

#[pymodule(name = "nobodywho")]
pub mod nobodywhopython {
    use pyo3::prelude::*;

    struct LogForwardingLayer;

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogForwardingLayer {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if !crate::PYTHON_LOGGING_AVAILABLE.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }

            let metadata = event.metadata();

            // Force all llama-cpp logs to TRACE level
            let level = if metadata.target().contains("llama") || metadata.target().contains("ggml")
            {
                log::Level::Trace
            } else {
                match *metadata.level() {
                    tracing::Level::ERROR => log::Level::Error,
                    tracing::Level::WARN => log::Level::Warn,
                    tracing::Level::INFO => log::Level::Info,
                    tracing::Level::DEBUG => log::Level::Debug,
                    tracing::Level::TRACE => log::Level::Trace,
                }
            };

            // Visitor that captures all fields, not just the message
            struct FieldVisitor {
                message: Option<String>,
                fields: Vec<(String, String)>,
            }

            impl tracing::field::Visit for FieldVisitor {
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "message" {
                        self.message = Some(value.to_string());
                    } else {
                        self.fields
                            .push((field.name().to_string(), value.to_string()));
                    }
                }

                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    let formatted = format!("{:?}", value);
                    if field.name() == "message" && self.message.is_none() {
                        self.message = Some(formatted);
                    } else if field.name() != "message" {
                        self.fields.push((field.name().to_string(), formatted));
                    }
                }
            }

            let mut visitor = FieldVisitor {
                message: None,
                fields: Vec::new(),
            };
            event.record(&mut visitor);

            // Build log message with file, line, and all structured fields
            let mut log_msg = String::new();

            // Add file and line number if available
            if let (Some(file), Some(line)) = (metadata.file(), metadata.line()) {
                log_msg.push_str(&format!("{}:{} ", file, line));
            }

            // Add the main message
            if let Some(message) = visitor.message {
                log_msg.push_str(&message);
            }

            // Add structured fields
            if !visitor.fields.is_empty() {
                log_msg.push(' ');
                for (i, (key, value)) in visitor.fields.iter().enumerate() {
                    if i > 0 {
                        log_msg.push_str(", ");
                    }
                    log_msg.push_str(&format!("{}={}", key, value));
                }
            }

            if !log_msg.is_empty() {
                log::logger().log(
                    &log::Record::builder()
                        .args(format_args!("{}", log_msg))
                        .level(level)
                        .target(metadata.target())
                        .file(metadata.file())
                        .line(metadata.line())
                        .build(),
                );
            }
        }
    }

    #[pymodule_init]
    fn init(_m: &Bound<'_, PyModule>) -> PyResult<()> {
        // Ensure Python threading is properly set up for background threads
        // This is safe to call even when Python is already initialized
        pyo3::Python::initialize();

        // STEP 1: Initialize rust log -> python logging bridge FIRST
        // By setting filter to Trace, we forward all logs and let Python's logging config handle filtering
        pyo3_log::Logger::new(_m.py(), pyo3_log::Caching::LoggersAndLevels)?
            .filter(log::LevelFilter::Trace)
            .install()
            .map_err(|e| pyo3::exceptions::PyRuntimeError::new_err(e.to_string()))?;

        // STEP 2: Initialize tracing subscriber with our custom layer
        // LogForwardingLayer forwards tracing events directly to the log crate
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber = tracing_subscriber::registry().with(LogForwardingLayer);

        // Try to set the global subscriber, ignore if already set (e.g., in tests)
        let _ = tracing::subscriber::set_global_default(subscriber);

        // STEP 3: Route llamacpp logs to tracing dispatcher
        // Flow: llamacpp -> tracing -> LogForwardingLayer -> log crate -> pyo3_log -> Python
        nobodywho::send_llamacpp_logs_to_tracing();

        // STEP 4: Enable log forwarding and register shutdown hook.
        // The atexit handler disables forwarding before Py_FinalizeEx so that
        // worker threads that are still alive don't call into a partially-destroyed
        // interpreter (which would cause SIGABRT).
        crate::PYTHON_LOGGING_AVAILABLE.store(true, std::sync::atomic::Ordering::Release);
        let atexit = _m.py().import("atexit")?;
        let cleanup_fn = wrap_pyfunction!(cleanup_logging, _m.py())?;
        atexit.call_method1("register", (cleanup_fn,))?;

        Ok(())
    }

    #[pyfunction]
    fn cleanup_logging() {
        crate::PYTHON_LOGGING_AVAILABLE.store(false, std::sync::atomic::Ordering::Release);
    }

    #[pymodule_export]
    use super::Audio;
    #[pymodule_export]
    use super::Chat;
    #[pymodule_export]
    use super::ChatAsync;
    #[pymodule_export]
    use super::ChatCompletion;
    #[pymodule_export]
    use super::ChatCompletionChoice;
    #[pymodule_export]
    use super::ChatCompletionChunk;
    #[pymodule_export]
    use super::ChatCompletionChunkChoice;
    #[pymodule_export]
    use super::ChatCompletionDelta;
    #[pymodule_export]
    use super::ChatCompletionFunction;
    #[pymodule_export]
    use super::ChatCompletionMessage;
    #[pymodule_export]
    use super::ChatCompletionStream;
    #[pymodule_export]
    use super::ChatCompletionToolCall;
    #[pymodule_export]
    use super::ChatCompletionsResource;
    #[pymodule_export]
    use super::ChatResource;
    #[pymodule_export]
    use super::ChatStats;
    #[pymodule_export]
    use super::CompletionUsage;
    #[pymodule_export]
    use super::ContextShiftOptions;
    #[pymodule_export]
    use super::CrossEncoder;
    #[pymodule_export]
    use super::CrossEncoderAsync;
    #[pymodule_export]
    use super::Decision;
    #[pymodule_export]
    use super::DecisionAsync;
    #[pymodule_export]
    use super::Device;
    #[pymodule_export]
    use super::Encoder;
    #[pymodule_export]
    use super::EncoderAsync;
    #[pymodule_export]
    use super::Image;
    #[pymodule_export]
    use super::Model;
    #[pymodule_export]
    use super::MtpConfig;
    #[pymodule_export]
    use super::NobodyWho;
    #[pymodule_export]
    use super::Prompt;
    #[pymodule_export]
    use super::Response;
    #[pymodule_export]
    use super::ResponseOutputMessage;
    #[pymodule_export]
    use super::ResponseOutputText;
    #[pymodule_export]
    use super::ResponseStream;
    #[pymodule_export]
    use super::ResponseStreamEvent;
    #[pymodule_export]
    use super::ResponseUsage;
    #[pymodule_export]
    use super::ResponsesResource;
    #[pymodule_export]
    use super::SamplerBuilder;
    #[pymodule_export]
    use super::SamplerConfig;
    #[pymodule_export]
    use super::SamplerPresets;
    #[pymodule_export]
    use super::Selection;
    #[pymodule_export]
    use super::SpeechToText;
    #[pymodule_export]
    use super::SpeechToTextAsync;
    #[pymodule_export]
    use super::Text;
    #[pymodule_export]
    use super::TextToSpeech;
    #[pymodule_export]
    use super::TokenStream;
    #[pymodule_export]
    use super::TokenStreamAsync;
    #[pymodule_export]
    use super::Tool;
    #[pymodule_export]
    use super::VoiceActivityDetection;
    #[pymodule_export]
    use super::VoiceActivityDetectionEvent;
    #[pymodule_export]
    use super::bash_tool;
    #[pymodule_export]
    use super::cosine_similarity;
    #[pymodule_export]
    use super::detect_device;
    #[pymodule_export]
    use super::download_model;
    #[pymodule_export]
    use super::get_cached_models;
    #[pymodule_export]
    use super::pick_model;
    #[pymodule_export]
    use super::python_tool;
    #[pymodule_export]
    use super::tool;
}
