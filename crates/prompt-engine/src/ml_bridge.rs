//! Resident PyTorch JSON-RPC 2.0 ML worker client with Win32 Job Object lifecycle,
//! byte-safe CP949-tolerant stderr streaming, progress routing, and idle VRAM auto-unload.
//!
//! Communicates with `tools/v3/ml_worker.py` (`python -X utf8 -u -W ignore -m v3.ml_worker`)
//! over newline-delimited stdin/stdout JSON-RPC 2.0.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;

use crate::traits::{EngineError, ProgressSink};

const MAX_STDERR_LINES: usize = 50;
const DEFAULT_IDLE_UNLOAD_SECS: f64 = 120.0;

/// Progress notification emitted by `ml_worker.py` (`method: "progress"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MlProgressEvent {
    pub request_id: u64,
    pub pct: f64,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// Output returned by `lora_produce` / `produce`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LoraProduceResult {
    pub prompts: Vec<String>,
    pub device: String,
    #[serde(default)]
    pub short: Vec<Vec<String>>,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub meta: Vec<Value>,
}

/// Configuration for [`MlWorkerClient`].
#[derive(Debug, Clone)]
pub struct MlWorkerConfig {
    /// Explicit Python interpreter path or venv folder (overrides `COMFYVIEW_PYTHON` and auto-discovery).
    pub python: Option<String>,
    /// Explicit `tools/` directory (overrides [`tools_dir`]).
    pub tools_dir: Option<PathBuf>,
    /// Optional application data directory (`COMFYVIEW_APP_DATA_DIR`, portable AppData pack root).
    pub app_data_dir: Option<PathBuf>,
    /// Optional V3 data directory (`COMFYVIEW_V3_DATA`) for mutable caches, DB, and checkpoints.
    pub data_dir: Option<PathBuf>,
    /// Optional executable directory override (for deterministic beside-exe path tests).
    pub exe_dir_override: Option<PathBuf>,
    /// Optional explicit read-only Danbooru Base Suite directory (`COMFYVIEW_BASE_SUITE_DIR`).
    pub base_suite_dir: Option<PathBuf>,
    /// Optional explicit read-only bundled `danbooru.csv` fallback (`COMFYVIEW_BUNDLED_DANBOORU_CSV`).
    pub bundled_danbooru_csv: Option<PathBuf>,
    /// Seconds of inactivity before automatically sending `unload_vram` (`None` uses 120s, `Some(0)` disables).
    pub idle_unload: Option<Duration>,
    /// Default timeout for heavy ML requests.
    pub request_timeout: Duration,
    /// Optional custom Python argv (used in unit tests to run inline `python -X utf8 -u -c "..."` mocks).
    pub custom_args: Option<Vec<String>>,
}

impl Default for MlWorkerConfig {
    fn default() -> Self {
        Self {
            python: None,
            tools_dir: None,
            app_data_dir: None,
            data_dir: None,
            exe_dir_override: None,
            base_suite_dir: None,
            bundled_danbooru_csv: None,
            idle_unload: Some(Duration::from_secs_f64(DEFAULT_IDLE_UNLOAD_SECS)),
            request_timeout: Duration::from_secs(600),
            custom_args: None,
        }
    }
}

pub(crate) fn has_worker_scripts(dir: &Path) -> bool {
    dir.join("v3").join("ml_worker.py").exists() || dir.join("v3").join("produce.py").exists()
}

pub(crate) fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

pub(crate) fn portable_runtime_python(runtime_dir: &Path) -> Option<PathBuf> {
    let candidates: &[PathBuf] = if cfg!(windows) {
        &[
            runtime_dir.join("python.exe"),
            runtime_dir.join("Scripts").join("python.exe"),
        ]
    } else {
        &[
            runtime_dir.join("bin").join("python"),
            runtime_dir.join("python"),
        ]
    };
    candidates.iter().find(|p| p.is_file()).cloned()
}

pub(crate) fn dev_fallback_env_disabled() -> bool {
    std::env::var("COMFYVIEW_DISABLE_DEV_FALLBACK")
        .ok()
        .is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
}

pub(crate) fn dev_workspace_tools_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tools")
}

pub(crate) fn dev_source_tree_exists() -> bool {
    dev_workspace_tools_dir()
        .join("v3")
        .join("ml_worker.py")
        .is_file()
}

/// Resolve the `comfyview-gpui` executable path for `--lexicon` subcommands strictly relative
/// to `exe_dir_override` or `std::env::current_exe()` (never `std::env::current_dir()`).
pub fn resolve_lexicon_binary(exe_dir_override: Option<&Path>) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "comfyview-gpui.exe"
    } else {
        "comfyview-gpui"
    };
    if let Some(dir) = exe_dir_override {
        let cand = dir.join(exe_name);
        return cand.is_file().then_some(cand);
    }
    if let Some(env_bin) = std::env::var_os("COMFYVIEW_LEXICON_BIN").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(env_bin);
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    if exe
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(exe_name))
        && exe.is_file()
    {
        return Some(exe);
    }
    let parent = exe.parent()?;
    let beside = parent.join(exe_name);
    if beside.is_file() {
        return Some(beside);
    }
    if parent
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("deps"))
    {
        if let Some(grandparent) = parent.parent() {
            let cand = grandparent.join(exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Resolve the `tools/` directory anchored to `explicit`, `COMFYVIEW_TOOLS_DIR`, beside-exe
/// portable layout (`<exe_dir>/ai-composer/tools`, `<exe_dir>/tools`), AppData portable layout
/// (`<app_data_dir>/ai-composer/tools`), and dev workspace fallback (never `current_dir()`).
pub fn resolve_tools_dir(
    explicit: Option<&Path>,
    exe_dir_override: Option<&Path>,
    app_data_dir: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Some(dir) = std::env::var_os("COMFYVIEW_TOOLS_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let exe_dir = exe_dir_override
        .map(Path::to_path_buf)
        .or_else(current_exe_dir);
    if let Some(dir) = exe_dir {
        for cand in [dir.join("ai-composer").join("tools"), dir.join("tools")] {
            if has_worker_scripts(&cand) {
                return cand;
            }
        }
    }
    let eff_app_data = app_data_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::v3_store::default_app_data_dir);
    let app_tools = eff_app_data.join("ai-composer").join("tools");
    if has_worker_scripts(&app_tools) {
        return app_tools;
    }
    if !dev_fallback_env_disabled() {
        let dev_tools = dev_workspace_tools_dir();
        if has_worker_scripts(&dev_tools) {
            return dev_tools;
        }
    }
    app_tools
}

/// Resolve the `tools/` directory:
/// `COMFYVIEW_TOOLS_DIR` -> `<exe_dir>/ai-composer/tools` -> `<exe_dir>/tools` -> `<app_data_dir>/ai-composer/tools` -> `CARGO_MANIFEST_DIR/../../tools`.
pub fn tools_dir() -> PathBuf {
    resolve_tools_dir(None, None, None)
}

pub(crate) fn venv_python(venv: &Path) -> Option<PathBuf> {
    [
        venv.join("Scripts").join("python.exe"),
        venv.join("bin").join("python"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn is_usable_python_on_path(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if cfg!(windows) && meta.len() == 0 {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        if lower.contains("windowsapps") {
            return false;
        }
    }
    true
}

fn resolve_command_in_dirs<I>(cmd_name: &str, dirs: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    if cmd_name.is_empty()
        || cmd_name.contains('/')
        || cmd_name.contains('\\')
        || cmd_name.contains(':')
    {
        return None;
    }
    let has_ext = Path::new(cmd_name).extension().is_some();
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if cfg!(windows) {
            if has_ext {
                let cand = dir.join(cmd_name);
                if is_usable_python_on_path(&cand) {
                    return Some(cand);
                }
            } else {
                for ext in [".exe", ".cmd", ".bat", ""] {
                    let cand = dir.join(format!("{cmd_name}{ext}"));
                    if is_usable_python_on_path(&cand) {
                        return Some(cand);
                    }
                }
            }
        } else {
            let cand = dir.join(cmd_name);
            if is_usable_python_on_path(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

pub(crate) fn resolve_command_on_path(cmd_name: &str) -> Option<PathBuf> {
    let path_os = std::env::var_os("PATH")?;
    resolve_command_in_dirs(cmd_name, std::env::split_paths(&path_os))
}

/// Discover Python interpreter with optional executable and app-data directory anchors:
/// explicit `chosen` -> `COMFYVIEW_PYTHON` -> portable beside-exe runtime -> portable AppData runtime
/// -> portable runtime beside `tools` -> workspace venvs -> `PATH` `"python"`.
pub fn find_python_with_dirs(
    chosen: Option<&str>,
    tools: &Path,
    exe_dir_override: Option<&Path>,
    app_data_dir: Option<&Path>,
) -> Result<PathBuf, EngineError> {
    if let Some(chosen) = chosen.map(str::trim).filter(|c| !c.is_empty()) {
        let path = PathBuf::from(chosen);
        if path.is_dir() {
            return venv_python(&path).ok_or_else(|| {
                EngineError::InvalidInput(format!("No Python found in environment: {chosen}"))
            });
        }
        if path.is_file() {
            return Ok(path);
        }
        if let Some(resolved) = resolve_command_on_path(chosen) {
            return Ok(resolved);
        }
        return Err(EngineError::InvalidInput(format!(
            "Configured Python interpreter does not exist: {chosen}"
        )));
    }

    if let Some(env_py) = std::env::var_os("COMFYVIEW_PYTHON").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(env_py));
    }

    let exe_dir = exe_dir_override
        .map(Path::to_path_buf)
        .or_else(current_exe_dir);
    if let Some(dir) = exe_dir {
        if let Some(py) = portable_runtime_python(&dir.join("ai-composer").join("runtime"))
            .or_else(|| portable_runtime_python(&dir.join("python")))
        {
            return Ok(py);
        }
    }

    let eff_app_data = app_data_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::v3_store::default_app_data_dir);
    if let Some(py) = portable_runtime_python(&eff_app_data.join("ai-composer").join("runtime")) {
        return Ok(py);
    }

    if let Some(parent) = tools.parent() {
        if let Some(py) = portable_runtime_python(&parent.join("runtime")) {
            return Ok(py);
        }
    }

    if !dev_fallback_env_disabled() && dev_source_tree_exists() {
        let homes = [
            tools.join("v3"),
            tools.to_path_buf(),
            tools.join(".."),
            tools.join("..").join(".."),
        ];
        for home in homes {
            for env_name in [".venv", "venv", "eg2-venv"] {
                if let Some(py) = venv_python(&home.join(env_name)) {
                    return Ok(py);
                }
            }
        }

        if let Some(py) =
            resolve_command_on_path("python").or_else(|| resolve_command_on_path("python3"))
        {
            return Ok(py);
        }
    }

    Err(EngineError::InvalidInput(
        "No AI Composer Python runtime installed. Run Set Up AI Composer to install.".into(),
    ))
}

/// Discover Python interpreter:
/// explicit `chosen` -> `COMFYVIEW_PYTHON` -> portable beside-exe / AppData runtime
/// -> `{tools/v3, tools, tools/.., tools/../..}/{.venv, venv, eg2-venv}` -> `PATH` `"python"`.
pub fn find_python(chosen: Option<&str>, tools: &Path) -> Result<PathBuf, EngineError> {
    find_python_with_dirs(chosen, tools, None, None)
}

/// Build the sanitized `PYTHONPATH` restricted exclusively to ComfyView script roots
/// (`tools`, `experiments/{multicast,autoloop,py}`) without inheriting host `PYTHONPATH`.
pub fn sanitized_pythonpath(tools: &Path) -> std::ffi::OsString {
    let mut roots = vec![tools.to_path_buf()];
    if let Some(exp_root) = tools.parent().map(|p| p.join("experiments")) {
        for sub in ["multicast", "autoloop", "py"] {
            let cand = exp_root.join(sub);
            if cand.is_dir() {
                roots.push(cand);
            }
        }
    }
    std::env::join_paths(&roots).unwrap_or_else(|_| tools.as_os_str().to_os_string())
}

/// Build default Python arguments for spawning the resident `v3.ml_worker` daemon
/// with bytecode suppression (`-B`), UTF-8 mode, and unbuffered stdio.
pub fn default_worker_args(idle_secs: f64) -> Vec<String> {
    vec![
        "-B".to_string(),
        "-X".to_string(),
        "utf8".to_string(),
        "-u".to_string(),
        "-W".to_string(),
        "ignore".to_string(),
        "-m".to_string(),
        "v3.ml_worker".to_string(),
        "--idle-unload-secs".to_string(),
        idle_secs.to_string(),
    ]
}

// ---------------------------------------------------------------------------
// Win32 Job Object RAII wrapper (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod job_obj {
    use std::os::windows::io::RawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, JobObjectExtendedLimitInformation, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    // `windows_sys::Win32::System::JobObjects::CreateJobObjectW` is gated on `Win32_Security`;
    // declare the exact kernel32 entry point with null-only attributes so `Cargo.toml` stays untouched.
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(
            lp_job_attributes: *const core::ffi::c_void,
            lp_name: *const u16,
        ) -> HANDLE;
    }

    use crate::traits::EngineError;

    pub(super) struct JobObject {
        handle: HANDLE,
    }

    // Win32 Job Object handles are kernel handles safe to send/share across threads when guarded.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl JobObject {
        pub(super) fn new_kill_on_close() -> Result<Self, EngineError> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(EngineError::Io(std::io::Error::last_os_error()));
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                return Err(EngineError::Io(err));
            }
            Ok(Self { handle })
        }

        pub(super) fn assign(&self, process_handle: RawHandle) -> Result<(), EngineError> {
            let ok = unsafe { AssignProcessToJobObject(self.handle, process_handle as HANDLE) };
            if ok == 0 {
                return Err(EngineError::Io(std::io::Error::last_os_error()));
            }
            Ok(())
        }

        pub(super) fn terminate(&self, exit_code: u32) {
            unsafe {
                let _ = TerminateJobObject(self.handle, exit_code);
            }
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(not(windows))]
mod job_obj {
    use crate::traits::EngineError;
    pub(super) struct JobObject;
    impl JobObject {
        pub(super) fn new_kill_on_close() -> Result<Self, EngineError> {
            Ok(Self)
        }
        pub(super) fn terminate(&self, _exit_code: u32) {}
    }
}

use job_obj::JobObject;

type ProgressCallback = Arc<dyn Fn(&MlProgressEvent) + Send + Sync>;

struct PendingRequest {
    tx: oneshot::Sender<Result<Value, EngineError>>,
    progress: Option<ProgressCallback>,
}

struct ActiveProcess {
    child: Child,
    stdin: ChildStdin,
    job: JobObject,
    stdout_task: tokio::task::JoinHandle<()>,
    stderr_task: tokio::task::JoinHandle<()>,
}

impl ActiveProcess {
    fn terminate_and_abort(&mut self) {
        self.job.terminate(1);
        let _ = self.child.start_kill();
        self.stdout_task.abort();
        self.stderr_task.abort();
    }
}

impl Drop for ActiveProcess {
    fn drop(&mut self) {
        self.terminate_and_abort();
    }
}

struct SharedState {
    config: MlWorkerConfig,
    process: AsyncMutex<Option<ActiveProcess>>,
    spawn_lock: AsyncMutex<()>,
    pending: Arc<StdMutex<HashMap<u64, PendingRequest>>>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    next_id: AtomicU64,
    in_flight: AtomicUsize,
    models_loaded: AtomicBool,
    started_at: Instant,
    last_activity_ms: AtomicU64,
    progress_tx: Arc<StdMutex<Option<mpsc::UnboundedSender<MlProgressEvent>>>>,
    watchdog_cancel: CancellationToken,
    watchdog_task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

pub type MlProgressCallback = Arc<dyn Fn(&MlProgressEvent) + Send + Sync>;

impl SharedState {
    fn touch_activity(&self) {
        let elapsed_ms = self.started_at.elapsed().as_millis() as u64;
        self.last_activity_ms.store(elapsed_ms, Ordering::Release);
    }

    fn idle_elapsed(&self) -> Duration {
        let now_ms = self.started_at.elapsed().as_millis() as u64;
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }

    fn fail_all_pending(&self, reason: &str) {
        let entries: Vec<PendingRequest> = {
            let mut guard = self.pending.lock().unwrap();
            guard.drain().map(|(_, v)| v).collect()
        };
        let tail = self.stderr_summary();
        let full_msg = if tail.is_empty() {
            reason.to_string()
        } else {
            format!("{reason}\nstderr tail:\n{tail}")
        };
        for entry in entries {
            let _ = entry.tx.send(Err(EngineError::Metadata(full_msg.clone())));
        }
    }

    fn stderr_summary(&self) -> String {
        let guard = self.stderr_tail.lock().unwrap();
        guard.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    fn ensure_watchdog(self: &Arc<Self>) {
        let Some(idle_dur) = self.config.idle_unload.filter(|d| !d.is_zero()) else {
            return;
        };
        let mut wd = self.watchdog_task.lock().unwrap();
        if wd.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let weak = Arc::downgrade(self);
        let stop_c = self.watchdog_cancel.clone();
        let tick = (idle_dur / 4).clamp(Duration::from_millis(25), Duration::from_secs(5));
        *wd = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_c.cancelled() => break,
                    _ = tokio::time::sleep(tick) => {}
                }
                let Some(shared_c) = weak.upgrade() else {
                    break;
                };
                let is_alive = {
                    let mut guard = shared_c.process.lock().await;
                    match guard.as_mut() {
                        Some(p) => matches!(p.child.try_wait(), Ok(None)),
                        None => false,
                    }
                };
                if !is_alive {
                    continue;
                }
                if shared_c.in_flight.load(Ordering::Acquire) == 0
                    && shared_c.models_loaded.load(Ordering::Acquire)
                    && shared_c.idle_elapsed() >= idle_dur
                {
                    let cancel = CancellationToken::new();
                    if MlWorkerClient::call_raw_inner(
                        &shared_c,
                        "unload_vram",
                        json!({}),
                        None,
                        &cancel,
                        Duration::from_secs(15),
                        false,
                    )
                    .await
                    .is_ok()
                    {
                        shared_c.models_loaded.store(false, Ordering::Release);
                    }
                }
            }
        }));
    }

    async fn ensure_running(self: &Arc<Self>) -> Result<(), EngineError> {
        {
            let mut guard = self.process.lock().await;
            if let Some(proc) = guard.as_mut() {
                match proc.child.try_wait() {
                    Ok(None) => {
                        self.ensure_watchdog();
                        return Ok(());
                    }
                    Ok(Some(_)) | Err(_) => {
                        guard.take();
                    }
                }
            }
        }

        let _spawn_guard = self.spawn_lock.lock().await;
        {
            let mut guard = self.process.lock().await;
            if let Some(proc) = guard.as_mut() {
                if matches!(proc.child.try_wait(), Ok(None)) {
                    self.ensure_watchdog();
                    return Ok(());
                }
                guard.take();
            }
        }

        let tools = resolve_tools_dir(
            self.config.tools_dir.as_deref(),
            self.config.exe_dir_override.as_deref(),
            self.config.app_data_dir.as_deref(),
        );
        let python = find_python_with_dirs(
            self.config.python.as_deref(),
            &tools,
            self.config.exe_dir_override.as_deref(),
            self.config.app_data_dir.as_deref(),
        )?;

        let mut cmd = Command::new(&python);
        cmd.current_dir(std::env::temp_dir());
        cmd.env("PYTHONNOUSERSITE", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONUTF8", "1")
            .env("PYTHONPATH", sanitized_pythonpath(&tools));
        if let Some(lexicon_bin) = resolve_lexicon_binary(self.config.exe_dir_override.as_deref()) {
            cmd.env("COMFYVIEW_LEXICON_BIN", lexicon_bin);
        }
        if let Some(ref app_data_dir) = self.config.app_data_dir {
            cmd.env("COMFYVIEW_APP_DATA_DIR", app_data_dir);
        }
        if let Some(ref data_dir) = self.config.data_dir {
            cmd.env("COMFYVIEW_V3_DATA", data_dir);
        }
        if let Some(ref base_suite_dir) = self.config.base_suite_dir {
            cmd.env("COMFYVIEW_BASE_SUITE_DIR", base_suite_dir);
        }
        if let Some(ref bundled_csv) = self.config.bundled_danbooru_csv {
            cmd.env("COMFYVIEW_BUNDLED_DANBOORU_CSV", bundled_csv);
        }
        if let Some(ref args) = self.config.custom_args {
            cmd.args(args);
        } else {
            let idle_secs = self
                .config
                .idle_unload
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            cmd.args(default_worker_args(idle_secs));
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        let job = JobObject::new_kill_on_close()?;
        let mut child = cmd.spawn().map_err(|e| {
            EngineError::Io(std::io::Error::new(
                e.kind(),
                format!("Failed to start ML worker ({}): {e}", python.display()),
            ))
        })?;

        #[cfg(windows)]
        if let Some(raw_handle) = child.raw_handle() {
            if let Err(err) = job.assign(raw_handle) {
                let _ = child.start_kill();
                return Err(err);
            }
        }

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Metadata("Failed to capture ML worker stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EngineError::Metadata("Failed to capture ML worker stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| EngineError::Metadata("Failed to capture ML worker stderr".into()))?;

        let stderr_tail_c = Arc::clone(&self.stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::with_capacity(512);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf)
                            .trim_end_matches(&['\r', '\n'][..])
                            .to_string();
                        log::debug!("[ml_worker stderr] {line}");
                        push_stderr_line(&stderr_tail_c, line);
                    }
                    Err(e) => {
                        let msg = format!("ml_worker stderr read error: {e}");
                        log::error!("{msg}");
                        push_stderr_line(&stderr_tail_c, msg);
                        break;
                    }
                }
            }
        });

        let pending_c = Arc::clone(&self.pending);
        let stderr_tail_for_out = Arc::clone(&self.stderr_tail);
        let progress_tx_ptr = Arc::clone(&self.progress_tx);
        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::with_capacity(4096);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => {
                        fail_pending_map(
                            &pending_c,
                            &stderr_tail_for_out,
                            "ML worker stdout closed unexpectedly",
                        );
                        break;
                    }
                    Ok(_) => {
                        let lossy = String::from_utf8_lossy(&buf);
                        let line = lossy.trim();
                        if line.is_empty() {
                            continue;
                        }
                        let Ok(val) = serde_json::from_str::<Value>(line) else {
                            let msg = format!("Malformed JSON-RPC frame from ML worker: {line}");
                            log::warn!("{msg}");
                            push_stderr_line(&stderr_tail_for_out, msg);
                            continue;
                        };
                        if val.get("method").and_then(|m| m.as_str()) == Some("progress") {
                            if let Some(params) = val.get("params") {
                                let req_id = params
                                    .get("request_id")
                                    .and_then(|v| v.as_u64())
                                    .unwrap_or(0);
                                let pct = params.get("pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                                let stage = params
                                    .get("stage")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let device =
                                    stage.strip_prefix("DEVICE ").map(|d| d.trim().to_string());
                                let ev = MlProgressEvent {
                                    request_id: req_id,
                                    pct,
                                    stage,
                                    device,
                                };
                                let cb = {
                                    let guard = pending_c.lock().unwrap();
                                    guard.get(&req_id).and_then(|p| p.progress.clone())
                                };
                                if let Some(cb) = cb {
                                    cb(&ev);
                                }
                                if let Some(tx) = progress_tx_ptr.lock().unwrap().as_ref() {
                                    let _ = tx.send(ev);
                                }
                            }
                            continue;
                        }

                        if let Some(req_id) = val.get("id").and_then(|v| v.as_u64()) {
                            let entry = {
                                let mut guard = pending_c.lock().unwrap();
                                guard.remove(&req_id)
                            };
                            if let Some(pending) = entry {
                                if let Some(err) = val.get("error") {
                                    let code =
                                        err.get("code").and_then(|c| c.as_i64()).unwrap_or(-32603);
                                    let msg = err
                                        .get("message")
                                        .and_then(|m| m.as_str())
                                        .unwrap_or("Unknown ML worker error");
                                    let mapped = if code == -32602 {
                                        EngineError::InvalidInput(format!(
                                            "ML worker invalid params ({code}): {msg}"
                                        ))
                                    } else {
                                        EngineError::Metadata(format!(
                                            "ML worker error ({code}): {msg}"
                                        ))
                                    };
                                    let _ = pending.tx.send(Err(mapped));
                                } else if let Some(res) = val.get("result") {
                                    let _ = pending.tx.send(Ok(res.clone()));
                                } else {
                                    let _ = pending.tx.send(Err(EngineError::Metadata(
                                        "Malformed JSON-RPC response without result or error"
                                            .into(),
                                    )));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("ML worker stdout read error: {e}");
                        log::error!("{msg}");
                        push_stderr_line(&stderr_tail_for_out, msg.clone());
                        fail_pending_map(&pending_c, &stderr_tail_for_out, &msg);
                        break;
                    }
                }
            }
        });

        let mut guard = self.process.lock().await;
        *guard = Some(ActiveProcess {
            child,
            stdin,
            job,
            stdout_task,
            stderr_task,
        });
        drop(guard);
        self.ensure_watchdog();
        self.touch_activity();
        Ok(())
    }
}

fn push_stderr_line(buf: &StdMutex<VecDeque<String>>, line: String) {
    let mut guard = buf.lock().unwrap();
    if guard.len() >= MAX_STDERR_LINES {
        guard.pop_front();
    }
    guard.push_back(line);
}

fn fail_pending_map(
    pending: &StdMutex<HashMap<u64, PendingRequest>>,
    stderr_tail: &StdMutex<VecDeque<String>>,
    reason: &str,
) {
    let entries: Vec<PendingRequest> = {
        let mut guard = pending.lock().unwrap();
        guard.drain().map(|(_, v)| v).collect()
    };
    if entries.is_empty() {
        return;
    }
    let tail = {
        let g = stderr_tail.lock().unwrap();
        g.iter().cloned().collect::<Vec<_>>().join("\n")
    };
    let msg = if tail.is_empty() {
        reason.to_string()
    } else {
        format!("{reason}\nstderr tail:\n{tail}")
    };
    for entry in entries {
        let _ = entry.tx.send(Err(EngineError::Metadata(msg.clone())));
    }
}

/// Long-lived async client managing a single resident `tools/v3/ml_worker.py` subprocess.
pub struct MlWorkerClient {
    shared: Arc<SharedState>,
}

impl MlWorkerClient {
    /// Create a new [`MlWorkerClient`] with optional idle VRAM unload watchdog.
    /// The Python process and watchdog task are started lazily inside [`SharedState::ensure_running`]
    /// so constructing [`MlWorkerClient`] outside a Tokio runtime never panics.
    pub fn new(config: MlWorkerConfig) -> Self {
        let shared = Arc::new(SharedState {
            config,
            process: AsyncMutex::new(None),
            spawn_lock: AsyncMutex::new(()),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            stderr_tail: Arc::new(StdMutex::new(VecDeque::with_capacity(MAX_STDERR_LINES))),
            next_id: AtomicU64::new(1),
            in_flight: AtomicUsize::new(0),
            models_loaded: AtomicBool::new(false),
            started_at: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            progress_tx: Arc::new(StdMutex::new(None)),
            watchdog_cancel: CancellationToken::new(),
            watchdog_task: StdMutex::new(None),
        });

        Self { shared }
    }

    /// Register a client-wide progress event channel (receives all `method: "progress"` frames).
    pub fn set_progress_channel(&self, tx: mpsc::UnboundedSender<MlProgressEvent>) {
        *self.shared.progress_tx.lock().unwrap() = Some(tx);
    }

    /// Return recent stderr lines captured from the worker (UTF-8 lossy, CP949-safe).
    pub fn recent_stderr(&self) -> Vec<String> {
        self.shared
            .stderr_tail
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .collect()
    }

    /// Return current number of in-flight RPC requests.
    pub fn in_flight_count(&self) -> usize {
        self.shared.in_flight.load(Ordering::Acquire)
    }

    /// Immediately terminate the Win32 Job Object (killing Python and all grandchild processes)
    /// and fail all pending callers without waiting.
    pub async fn cancel_active(&self) -> Result<(), EngineError> {
        {
            let mut guard = self.shared.process.lock().await;
            if let Some(mut proc) = guard.take() {
                proc.terminate_and_abort();
                drop(proc);
            }
        }
        self.shared.models_loaded.store(false, Ordering::Release);
        self.shared.fail_all_pending("ML worker cancelled");
        Ok(())
    }

    /// Send `shutdown` cleanly, unloading VRAM and stopping the worker process.
    pub async fn shutdown(&self) -> Result<Value, EngineError> {
        let is_running = {
            let mut guard = self.shared.process.lock().await;
            if let Some(p) = guard.as_mut() {
                matches!(p.child.try_wait(), Ok(None))
            } else {
                false
            }
        };
        if !is_running {
            return Ok(json!({"ok": true, "shutdown": true}));
        }
        let cancel = CancellationToken::new();
        let res = Self::call_raw_inner(
            &self.shared,
            "shutdown",
            json!({}),
            None,
            &cancel,
            Duration::from_secs(15),
            false,
        )
        .await;
        self.shared.models_loaded.store(false, Ordering::Release);
        let mut guard = self.shared.process.lock().await;
        if let Some(mut proc) = guard.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), proc.child.wait()).await;
            drop(proc);
        }
        res
    }

    pub async fn ping(&self) -> Result<Value, EngineError> {
        let cancel = CancellationToken::new();
        Self::call_raw_inner(
            &self.shared,
            "ping",
            json!({}),
            None,
            &cancel,
            Duration::from_secs(10),
            false,
        )
        .await
    }

    fn status_timeout(&self) -> Duration {
        self.shared.config.request_timeout
    }

    pub async fn status(&self) -> Result<Value, EngineError> {
        let cancel = CancellationToken::new();
        Self::call_raw_inner(
            &self.shared,
            "status",
            json!({}),
            None,
            &cancel,
            self.status_timeout(),
            false,
        )
        .await
    }

    pub async fn unload_vram(&self) -> Result<Value, EngineError> {
        let is_running = {
            let mut guard = self.shared.process.lock().await;
            if let Some(p) = guard.as_mut() {
                matches!(p.child.try_wait(), Ok(None))
            } else {
                false
            }
        };
        if !is_running {
            self.shared.models_loaded.store(false, Ordering::Release);
            return Ok(json!({"unloaded": true}));
        }
        let cancel = CancellationToken::new();
        let res = Self::call_raw_inner(
            &self.shared,
            "unload_vram",
            json!({}),
            None,
            &cancel,
            Duration::from_secs(30),
            false,
        )
        .await?;
        self.shared.models_loaded.store(false, Ordering::Release);
        Ok(res)
    }

    pub async fn lora_produce(
        &self,
        params: Value,
        progress: Option<&dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<LoraProduceResult, EngineError> {
        let sink_cb = progress.map(|s| {
            // Note: callers needing lifetime-free progress can also use `set_progress_channel` or `call_rpc_with_callback`.
            let _ = s;
        });
        let _ = sink_cb;
        let (tx, mut rx) = mpsc::unbounded_channel::<MlProgressEvent>();
        let cb: ProgressCallback = Arc::new(move |ev: &MlProgressEvent| {
            let _ = tx.send(ev.clone());
        });
        let timeout = self.shared.config.request_timeout;
        let fut = Self::call_raw_inner(
            &self.shared,
            "lora_produce",
            params,
            Some(cb),
            cancel,
            timeout,
            true,
        );
        tokio::pin!(fut);
        let val = loop {
            tokio::select! {
                res = &mut fut => break res?,
                Some(ev) = rx.recv() => {
                    if let Some(sink) = progress {
                        sink.emit_progress("v3-produce-progress", ev.pct, &ev.stage);
                    }
                }
            }
        };
        while let Ok(ev) = rx.try_recv() {
            if let Some(sink) = progress {
                sink.emit_progress("v3-produce-progress", ev.pct, &ev.stage);
            }
        }
        serde_json::from_value(val).map_err(EngineError::Json)
    }

    pub async fn lora_retrain(
        &self,
        params: Value,
        progress: Option<&dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let (tx, mut rx) = mpsc::unbounded_channel::<MlProgressEvent>();
        let cb: ProgressCallback = Arc::new(move |ev: &MlProgressEvent| {
            let _ = tx.send(ev.clone());
        });
        let timeout = self.shared.config.request_timeout;
        let fut = Self::call_raw_inner(
            &self.shared,
            "lora_retrain",
            params,
            Some(cb),
            cancel,
            timeout,
            true,
        );
        tokio::pin!(fut);
        let val = loop {
            tokio::select! {
                res = &mut fut => break res?,
                Some(ev) = rx.recv() => {
                    if let Some(sink) = progress {
                        sink.emit_progress("v3-retrain-progress", ev.pct, &ev.stage);
                    }
                }
            }
        };
        while let Ok(ev) = rx.try_recv() {
            if let Some(sink) = progress {
                sink.emit_progress("v3-retrain-progress", ev.pct, &ev.stage);
            }
        }
        Ok(val)
    }

    pub async fn lora_lm(
        &self,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let timeout = self.shared.config.request_timeout;
        Self::call_raw_inner(&self.shared, "lora_lm", params, None, cancel, timeout, true).await
    }

    pub async fn failure_ml(
        &self,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let timeout = self.shared.config.request_timeout;
        Self::call_raw_inner(
            &self.shared,
            "failure_ml",
            params,
            None,
            cancel,
            timeout,
            true,
        )
        .await
    }

    pub async fn qwen_reranker(
        &self,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let timeout = self.shared.config.request_timeout;
        Self::call_raw_inner(
            &self.shared,
            "qwen_reranker",
            params,
            None,
            cancel,
            timeout,
            true,
        )
        .await
    }

    pub async fn pixai_eval(
        &self,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let timeout = self.shared.config.request_timeout;
        Self::call_raw_inner(
            &self.shared,
            "pixai_eval",
            params,
            None,
            cancel,
            timeout,
            true,
        )
        .await
    }

    pub async fn gen(
        &self,
        params: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, EngineError> {
        let timeout = self.shared.config.request_timeout;
        Self::call_raw_inner(&self.shared, "gen", params, None, cancel, timeout, true).await
    }

    /// Invoke any JSON-RPC method on the resident worker with optional progress callback,
    /// timeout, and cancellation.
    pub async fn call_rpc(
        &self,
        method: &str,
        params: Value,
        progress: Option<MlProgressCallback>,
        cancel: &CancellationToken,
        timeout: Option<Duration>,
    ) -> Result<Value, EngineError> {
        let marks_loaded = matches!(
            method,
            "lora_produce"
                | "produce"
                | "lora_retrain"
                | "lora_lm"
                | "failure_ml"
                | "qwen_reranker"
                | "pixai_eval"
                | "gen"
        );
        Self::call_raw_inner(
            &self.shared,
            method,
            params,
            progress,
            cancel,
            timeout.unwrap_or(self.shared.config.request_timeout),
            marks_loaded,
        )
        .await
    }

    async fn call_raw_inner(
        shared: &Arc<SharedState>,
        method: &str,
        params: Value,
        progress: Option<ProgressCallback>,
        cancel: &CancellationToken,
        timeout: Duration,
        marks_loaded: bool,
    ) -> Result<Value, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput(
                "ML worker request cancelled".into(),
            ));
        }

        shared.ensure_running().await?;
        shared.in_flight.fetch_add(1, Ordering::AcqRel);
        shared.touch_activity();

        struct InFlightGuard<'a>(&'a SharedState);
        impl Drop for InFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
                self.0.touch_activity();
            }
        }
        let _flight_guard = InFlightGuard(shared);

        let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = shared.pending.lock().unwrap();
            guard.insert(id, PendingRequest { tx, progress });
        }

        let frame = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;

        let write_res: Result<(), EngineError> = {
            let mut guard = shared.process.lock().await;
            let Some(proc) = guard.as_mut() else {
                shared.pending.lock().unwrap().remove(&id);
                return Err(EngineError::Metadata(
                    "ML worker process not running".into(),
                ));
            };
            let line = format!("{frame}\n");
            proc.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(EngineError::Io)?;
            proc.stdin.flush().await.map_err(EngineError::Io)
        };
        if let Err(err) = write_res {
            shared.pending.lock().unwrap().remove(&id);
            return Err(err);
        }

        if marks_loaded {
            shared.models_loaded.store(true, Ordering::Release);
        }

        let res = tokio::select! {
            _ = cancel.cancelled() => {
                // Terminate the Job Object immediately so no zombie GPU process survives cancellation.
                let mut guard = shared.process.lock().await;
                if let Some(mut proc) = guard.take() {
                    proc.terminate_and_abort();
                    drop(proc);
                }
                shared.models_loaded.store(false, Ordering::Release);
                shared.fail_all_pending("ML worker request cancelled");
                Err(EngineError::InvalidInput("ML worker request cancelled".into()))
            }
            _ = tokio::time::sleep(timeout) => {
                shared.pending.lock().unwrap().remove(&id);
                Err(EngineError::Http(format!("ML worker request `{method}` timed out after {timeout:?}")))
            }
            outcome = rx => {
                match outcome {
                    Ok(inner) => inner,
                    Err(_) => Err(EngineError::Metadata(
                        "ML worker closed before replying".into()
                    )),
                }
            }
        };

        res
    }
}

impl Drop for MlWorkerClient {
    fn drop(&mut self) {
        self.shared.watchdog_cancel.cancel();
        if let Ok(mut wd) = self.shared.watchdog_task.lock() {
            if let Some(task) = wd.take() {
                task.abort();
            }
        }
        // Synchronously terminate JobObject & kill child if still attached.
        if let Ok(mut guard) = self.shared.process.try_lock() {
            if let Some(mut proc) = guard.take() {
                proc.terminate_and_abort();
                drop(proc);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::FnProgress;

    fn test_python_exe() -> String {
        // Resolve the real Python interpreter via `find_python` so tests run cleanly on any machine.
        find_python(None, &tools_dir())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "python".to_string())
    }

    #[test]
    fn find_python_prefers_explicit_and_discovers_venv() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let venv = tools.join("v3").join(".venv");
        let exe = if cfg!(windows) {
            venv.join("Scripts").join("python.exe")
        } else {
            venv.join("bin").join("python")
        };
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();

        assert_eq!(
            find_python(Some(exe.to_str().unwrap()), &tools).unwrap(),
            exe
        );
        assert_eq!(
            find_python(Some(venv.to_str().unwrap()), &tools).unwrap(),
            exe
        );
        assert!(find_python(Some(r"Z:\definitely_missing\python.exe"), &tools).is_err());

        if std::env::var_os("COMFYVIEW_PYTHON").is_none() {
            assert_eq!(find_python(None, &tools).unwrap(), exe);
        }
    }

    #[test]
    fn find_python_resolves_bare_command_on_path_and_rejects_missing_command() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let stub_dir = dir.path().join("Microsoft").join("WindowsApps");
        let real_dir = dir.path().join("bin");
        std::fs::create_dir_all(&stub_dir).unwrap();
        std::fs::create_dir_all(&real_dir).unwrap();

        let exe_name = if cfg!(windows) {
            "fake_py_test.exe"
        } else {
            "fake_py_test"
        };
        if cfg!(windows) {
            std::fs::write(stub_dir.join(exe_name), b"").unwrap();
        }
        let real_exe = real_dir.join(exe_name);
        std::fs::write(&real_exe, b"real-python-stub").unwrap();

        let resolved = resolve_command_in_dirs("fake_py_test", [stub_dir, real_dir]);
        assert_eq!(resolved.as_deref(), Some(real_exe.as_path()));

        assert!(find_python(Some("definitely_missing_python_cmd_xyz987"), &tools).is_err());
        assert!(find_python(Some("./definitely_missing_python_cmd_xyz987"), &tools).is_err());

        if resolve_command_on_path("python").is_some() {
            let py = find_python(Some("python"), &tools).unwrap();
            assert!(py.is_file(), "expected resolved PATH python file: {py:?}");
        }
    }

    #[tokio::test]
    async fn mock_worker_handles_jsonrpc_progress_and_cp949_stderr() {
        let script = r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "ping":
        sys.stderr.buffer.write(b"cp949:\xb0\xa1\n")
        sys.stderr.buffer.write(b"after_non_utf8\n")
        sys.stderr.buffer.flush()
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True, "pid": 42}}), flush=True)
    elif m == "lora_produce":
        print(json.dumps({"jsonrpc": "2.0", "method": "progress", "params": {"request_id": rid, "pct": 0.0, "stage": "DEVICE cpu"}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "method": "progress", "params": {"request_id": rid, "pct": 100.0, "stage": "1/1"}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"prompts": ["1girl, solo, smile"], "device": "cpu", "short": [[]], "count": 1, "meta": []}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True, "shutdown": True}}), flush=True)
        break
"#;
        let client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(10),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script.into(),
            ]),
            ..Default::default()
        });

        let ping_res = client.ping().await.unwrap();
        assert_eq!(ping_res["ok"], json!(true));

        let events = Arc::new(StdMutex::new(Vec::<(f64, String)>::new()));
        let events_c = Arc::clone(&events);
        let sink = FnProgress::new(move |_: &str, pct: f64, stage: &str| {
            events_c.lock().unwrap().push((pct, stage.to_string()));
        });
        let cancel = CancellationToken::new();
        let prod = client
            .lora_produce(json!({"count": 1}), Some(&sink), &cancel)
            .await
            .unwrap();
        assert_eq!(prod.prompts, vec!["1girl, solo, smile"]);
        assert_eq!(prod.device, "cpu");

        let logged_progress = events.lock().unwrap().clone();
        assert!(logged_progress.iter().any(|(_, s)| s == "DEVICE cpu"));
        assert!(logged_progress
            .iter()
            .any(|(p, _)| (*p - 100.0).abs() < 1e-6));

        let _ = client.shutdown().await.unwrap();
        // Give stderr reader a brief moment to flush remaining lines.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let stderr_lines = client.recent_stderr();
        assert!(
            stderr_lines.iter().any(|l| l.contains("cp949:")),
            "expected cp949 line in stderr: {stderr_lines:?}"
        );
        assert!(
            stderr_lines.iter().any(|l| l.contains("after_non_utf8")),
            "stderr reader must survive non-UTF8 bytes: {stderr_lines:?}"
        );
    }

    #[test]
    fn constructing_client_outside_tokio_runtime_does_not_panic() {
        let client = MlWorkerClient::new(MlWorkerConfig {
            idle_unload: Some(Duration::from_secs(10)),
            ..Default::default()
        });
        assert_eq!(client.in_flight_count(), 0);
    }

    #[tokio::test]
    async fn set_progress_channel_after_spawn_receives_events() {
        let script = r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "ping":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True}}), flush=True)
    elif m == "lora_produce":
        print(json.dumps({"jsonrpc": "2.0", "method": "progress", "params": {"request_id": rid, "pct": 42.0, "stage": "late_sub"}}), flush=True)
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"prompts": ["1girl"], "device": "cpu", "short": [[]], "count": 1, "meta": []}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True}}), flush=True)
        break
"#;
        let client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(10),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script.into(),
            ]),
            ..Default::default()
        });

        // Spawn `stdout_task` BEFORE registering the client-wide progress channel.
        assert_eq!(client.ping().await.unwrap()["ok"], json!(true));

        let (tx, mut rx) = mpsc::unbounded_channel();
        client.set_progress_channel(tx);

        let cancel = CancellationToken::new();
        let _ = client
            .lora_produce(json!({"count": 1}), None, &cancel)
            .await
            .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("progress event must arrive after late set_progress_channel")
            .expect("channel open");
        assert_eq!(ev.stage, "late_sub");
        assert!((ev.pct - 42.0).abs() < 1e-6);

        let _ = client.shutdown().await;
    }

    #[tokio::test]
    async fn status_respects_request_timeout_without_60s_clamp() {
        let long_client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(600),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                r#"
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if req["method"] == "status":
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {"ok": True, "cuda": {"available": False}, "loaded": []}}), flush=True)
    elif req["method"] == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {"ok": True}}), flush=True)
        break
"#.into(),
            ]),
            ..Default::default()
        });
        assert_eq!(long_client.status_timeout(), Duration::from_secs(600));
        let ok_status = long_client
            .status()
            .await
            .expect("status with 600s timeout");
        assert_eq!(ok_status["ok"], json!(true));
        let _ = long_client.shutdown().await;

        let short_client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_millis(150),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                r#"
import json, sys, time
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if req["method"] == "status":
        time.sleep(2.0)
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {"ok": True}}), flush=True)
"#
                .into(),
            ]),
            ..Default::default()
        });
        assert_eq!(short_client.status_timeout(), Duration::from_millis(150));
        let err = short_client
            .status()
            .await
            .expect_err("short request_timeout must apply to status()");
        let msg = err.to_string();
        assert!(
            msg.contains("status") && msg.contains("timed out"),
            "unexpected status timeout error: {msg}"
        );
    }

    #[tokio::test]
    async fn idle_timer_automatically_triggers_unload_vram() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("unloaded.txt");
        let script = format!(
            r#"
import json, pathlib, sys
marker = pathlib.Path(r"{}")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "gen":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"prompts": ["1girl"]}}}}), flush=True)
    elif m == "unload_vram":
        marker.write_text("unloaded", encoding="utf-8")
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"unloaded": True}}}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({{"jsonrpc": "2.0", "id": rid, "result": {{"ok": True}}}}), flush=True)
        break
"#,
            marker.display()
        );

        let client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: Some(Duration::from_millis(120)),
            request_timeout: Duration::from_secs(10),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script,
            ]),
            ..Default::default()
        });

        let cancel = CancellationToken::new();
        let _ = client.gen(json!({"n": 1}), &cancel).await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !marker.exists() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(
            marker.exists(),
            "expected idle watchdog to trigger unload_vram RPC"
        );
        let _ = client.shutdown().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win32_job_object_terminates_grandchild_on_cancel_active() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let script = format!(
            r#"
import json, pathlib, subprocess, sys, time
pid_file = pathlib.Path(r"{}")
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pid_file.write_text(str(child.pid), encoding="utf-8")
for line in sys.stdin:
    req = json.loads(line)
    # Never reply to 'gen' so cancel_active interrupts mid-flight
    if req["method"] == "ping":
        print(json.dumps({{"jsonrpc": "2.0", "id": req["id"], "result": {{"ok": True}}}}), flush=True)
    else:
        time.sleep(60)
"#,
            pid_file.display()
        );

        let client = Arc::new(MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            idle_unload: None,
            request_timeout: Duration::from_secs(30),
            custom_args: Some(vec![
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script,
            ]),
            ..Default::default()
        }));

        assert_eq!(client.ping().await.unwrap()["ok"], json!(true));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !pid_file.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let child_pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let client_c = Arc::clone(&client);
        let cancel = CancellationToken::new();
        let call_task = tokio::spawn(async move { client_c.gen(json!({"n": 1}), &cancel).await });
        tokio::time::sleep(Duration::from_millis(80)).await;

        client.cancel_active().await.unwrap();
        let call_res = tokio::time::timeout(Duration::from_secs(2), call_task)
            .await
            .expect("pending caller must fail immediately on cancel_active")
            .unwrap();
        assert!(call_res.is_err());

        // Verify the grandchild process is dead (OpenProcess + WaitForSingleObject/GetExitCodeProcess via tasklist or Win32).
        tokio::time::sleep(Duration::from_millis(100)).await;
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, child_pid) };
        if !handle.is_null() {
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            unsafe {
                CloseHandle(handle);
            }
            if ok != 0 {
                assert_ne!(
                    exit_code, STILL_ACTIVE as u32,
                    "grandchild pid {child_pid} survived TerminateJobObject!"
                );
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn win32_job_object_terminates_grandchild_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild_drop.pid");
        let script = format!(
            r#"
import json, pathlib, subprocess, sys, time
pid_file = pathlib.Path(r"{}")
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pid_file.write_text(str(child.pid), encoding="utf-8")
for line in sys.stdin:
    req = json.loads(line)
    print(json.dumps({{"jsonrpc": "2.0", "id": req["id"], "result": {{"ok": True}}}}), flush=True)
"#,
            pid_file.display()
        );

        let child_pid: u32 = {
            let client = MlWorkerClient::new(MlWorkerConfig {
                python: Some(test_python_exe()),
                idle_unload: None,
                request_timeout: Duration::from_secs(10),
                custom_args: Some(vec![
                    "-X".into(),
                    "utf8".into(),
                    "-u".into(),
                    "-c".into(),
                    script,
                ]),
                ..Default::default()
            });
            assert_eq!(client.ping().await.unwrap()["ok"], json!(true));
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && !pid_file.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        }; // `client` dropped here -> JobObject terminates & closes handle (`KILL_ON_JOB_CLOSE`)

        tokio::time::sleep(Duration::from_millis(100)).await;
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, child_pid) };
        if !handle.is_null() {
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            unsafe {
                CloseHandle(handle);
            }
            if ok != 0 {
                assert_ne!(
                    exit_code, STILL_ACTIVE as u32,
                    "grandchild pid {child_pid} survived MlWorkerClient::Drop!"
                );
            }
        }
    }

    #[test]
    fn resolve_lexicon_binary_anchors_to_exe_dir_override() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve_lexicon_binary(Some(dir.path())), None);

        let exe_name = if cfg!(windows) {
            "comfyview-gpui.exe"
        } else {
            "comfyview-gpui"
        };
        let fake_exe = dir.path().join(exe_name);
        std::fs::write(&fake_exe, b"stub-exe").unwrap();
        assert_eq!(resolve_lexicon_binary(Some(dir.path())), Some(fake_exe));
    }

    #[test]
    fn resolve_tools_dir_and_find_python_support_portable_layouts() {
        let exe_dir = tempfile::tempdir().unwrap();
        let app_dir = tempfile::tempdir().unwrap();

        let app_tools = app_dir.path().join("ai-composer").join("tools");
        std::fs::create_dir_all(app_tools.join("v3")).unwrap();
        std::fs::write(app_tools.join("v3").join("ml_worker.py"), b"# stub").unwrap();

        let app_py = if cfg!(windows) {
            app_dir
                .path()
                .join("ai-composer")
                .join("runtime")
                .join("python.exe")
        } else {
            app_dir
                .path()
                .join("ai-composer")
                .join("runtime")
                .join("bin")
                .join("python")
        };
        std::fs::create_dir_all(app_py.parent().unwrap()).unwrap();
        std::fs::write(&app_py, b"stub-app-py").unwrap();

        if std::env::var_os("COMFYVIEW_TOOLS_DIR").is_none() {
            assert_eq!(
                resolve_tools_dir(None, Some(exe_dir.path()), Some(app_dir.path())),
                app_tools
            );
        }
        if std::env::var_os("COMFYVIEW_PYTHON").is_none() {
            assert_eq!(
                find_python_with_dirs(None, &app_tools, Some(exe_dir.path()), Some(app_dir.path()))
                    .unwrap(),
                app_py
            );
        }

        // Beside-exe portable layout must take precedence over AppData pack
        let exe_tools = exe_dir.path().join("ai-composer").join("tools");
        std::fs::create_dir_all(exe_tools.join("v3")).unwrap();
        std::fs::write(exe_tools.join("v3").join("ml_worker.py"), b"# stub").unwrap();
        let exe_py = if cfg!(windows) {
            exe_dir
                .path()
                .join("ai-composer")
                .join("runtime")
                .join("python.exe")
        } else {
            exe_dir
                .path()
                .join("ai-composer")
                .join("runtime")
                .join("bin")
                .join("python")
        };
        std::fs::create_dir_all(exe_py.parent().unwrap()).unwrap();
        std::fs::write(&exe_py, b"stub-exe-py").unwrap();

        if std::env::var_os("COMFYVIEW_TOOLS_DIR").is_none() {
            assert_eq!(
                resolve_tools_dir(None, Some(exe_dir.path()), Some(app_dir.path())),
                exe_tools
            );
        }
        if std::env::var_os("COMFYVIEW_PYTHON").is_none() {
            assert_eq!(
                find_python_with_dirs(None, &exe_tools, Some(exe_dir.path()), Some(app_dir.path()))
                    .unwrap(),
                exe_py
            );
        }

        let args = default_worker_args(120.0);
        assert_eq!(args.first().map(String::as_str), Some("-B"));
        assert!(args.contains(&"v3.ml_worker".to_string()));
    }

    #[tokio::test]
    async fn spawned_worker_enforces_isolation_env_sanitized_pythonpath_lexicon_and_temp_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let pack_root = dir.path().join("pack");
        let tools = pack_root.join("tools");
        let exp_mc = pack_root.join("experiments").join("multicast");
        let exp_al = pack_root.join("experiments").join("autoloop");
        let exp_py = pack_root.join("experiments").join("py");
        for p in [&tools, &exp_mc, &exp_al, &exp_py] {
            std::fs::create_dir_all(p).unwrap();
        }
        let exe_dir = dir.path().join("app_install");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe_name = if cfg!(windows) {
            "comfyview-gpui.exe"
        } else {
            "comfyview-gpui"
        };
        let fake_lexicon = exe_dir.join(exe_name);
        std::fs::write(&fake_lexicon, b"stub-exe").unwrap();

        let app_data = dir.path().join("appdata");
        let v3_data = dir.path().join("v3data");

        let script = r#"
import json, os, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if req["method"] == "ping":
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {
            "cwd": os.getcwd(),
            "dont_write_bytecode": bool(sys.dont_write_bytecode),
            "PYTHONNOUSERSITE": os.environ.get("PYTHONNOUSERSITE"),
            "PYTHONDONTWRITEBYTECODE": os.environ.get("PYTHONDONTWRITEBYTECODE"),
            "PYTHONUTF8": os.environ.get("PYTHONUTF8"),
            "PYTHONPATH": os.environ.get("PYTHONPATH", ""),
            "COMFYVIEW_LEXICON_BIN": os.environ.get("COMFYVIEW_LEXICON_BIN"),
            "COMFYVIEW_APP_DATA_DIR": os.environ.get("COMFYVIEW_APP_DATA_DIR"),
            "COMFYVIEW_V3_DATA": os.environ.get("COMFYVIEW_V3_DATA"),
        }}), flush=True)
    elif req["method"] == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": req["id"], "result": {"ok": True}}), flush=True)
        break
"#;
        let client = MlWorkerClient::new(MlWorkerConfig {
            python: Some(test_python_exe()),
            tools_dir: Some(tools.clone()),
            app_data_dir: Some(app_data.clone()),
            data_dir: Some(v3_data.clone()),
            exe_dir_override: Some(exe_dir.clone()),
            base_suite_dir: None,
            bundled_danbooru_csv: None,
            idle_unload: None,
            request_timeout: Duration::from_secs(10),
            custom_args: Some(vec![
                "-B".into(),
                "-X".into(),
                "utf8".into(),
                "-u".into(),
                "-c".into(),
                script.into(),
            ]),
        });

        let info = client.ping().await.unwrap();
        let _ = client.shutdown().await;

        assert_eq!(info["dont_write_bytecode"], json!(true));
        assert_eq!(info["PYTHONNOUSERSITE"], json!("1"));
        assert_eq!(info["PYTHONDONTWRITEBYTECODE"], json!("1"));
        assert_eq!(info["PYTHONUTF8"], json!("1"));
        assert_eq!(
            PathBuf::from(info["COMFYVIEW_LEXICON_BIN"].as_str().unwrap()),
            fake_lexicon
        );
        assert_eq!(
            PathBuf::from(info["COMFYVIEW_APP_DATA_DIR"].as_str().unwrap()),
            app_data
        );
        assert_eq!(
            PathBuf::from(info["COMFYVIEW_V3_DATA"].as_str().unwrap()),
            v3_data
        );

        let child_cwd = PathBuf::from(info["cwd"].as_str().unwrap());
        let expected_temp = std::env::temp_dir();
        assert_eq!(
            std::fs::canonicalize(&child_cwd).unwrap_or(child_cwd),
            std::fs::canonicalize(&expected_temp).unwrap_or(expected_temp)
        );

        let py_paths: Vec<PathBuf> =
            std::env::split_paths(info["PYTHONPATH"].as_str().unwrap()).collect();
        assert_eq!(py_paths, vec![tools.clone(), exp_mc, exp_al, exp_py]);

        // Verify sanitized_pythonpath never inherits arbitrary host PYTHONPATH entries
        let sanitized = sanitized_pythonpath(&tools);
        let sanitized_vec: Vec<PathBuf> = std::env::split_paths(&sanitized).collect();
        assert!(
            !sanitized_vec
                .iter()
                .any(|p| p.to_string_lossy().contains("poisoned")),
            "sanitized PYTHONPATH must only include ComfyView script roots"
        );
    }
}
