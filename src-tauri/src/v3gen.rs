//! The v3 prompt generator (`tools/v3/produce.py`), run from the app.
//!
//! The generator is a small language model inside a scene compiler, chosen over three blind rounds
//! the user sorted (2026-10-13..15). Rewriting it in Rust would mean a second implementation to
//! keep in step with the one that was measured, so the app runs the measured one: a Python
//! process, CPU only (it must not take video memory from ComfyUI), writing one prompt a line to a
//! temp file. Its progress lines (`k/n` on stderr) become `v3-produce-progress` events.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use tauri::{Emitter, Window};

/// The generator's scripts: `COMFYVIEW_TOOLS_DIR` when set, else a `tools` folder beside the
/// executable (an installed copy), else the source tree's own (a dev build).
fn tools_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("COMFYVIEW_TOOLS_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("tools")));
    match beside_exe {
        Some(dir) if dir.join("v3").join("produce.py").exists() => dir,
        _ => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("tools"),
    }
}

/// A virtual environment's interpreter, on Windows or elsewhere.
fn venv_python(venv: &Path) -> Option<PathBuf> {
    [venv.join("Scripts").join("python.exe"), venv.join("bin").join("python")]
        .into_iter()
        .find(|p| p.is_file())
}

/// The Python to run the generator with (it needs torch and numpy). The one set in the v3 tab
/// wins and must exist; then `COMFYVIEW_PYTHON`; then a `.venv` / `venv` in `tools/v3`, `tools`
/// or the folder above it; then `python` on the PATH.
fn find_python(chosen: Option<&str>, tools: &Path) -> Result<PathBuf, String> {
    if let Some(chosen) = chosen.map(str::trim).filter(|c| !c.is_empty()) {
        let path = PathBuf::from(chosen);
        if path.is_dir() {
            return venv_python(&path).ok_or_else(|| format!("no Python found in the environment {chosen}"));
        }
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!("the Python set in the v3 tab does not exist: {chosen}"))
        };
    }
    if let Some(env) = std::env::var_os("COMFYVIEW_PYTHON").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(env));
    }
    let homes = [tools.join("v3"), tools.to_path_buf(), tools.join("..")];
    homes
        .iter()
        .flat_map(|home| [home.join(".venv"), home.join("venv")])
        .find_map(|venv| venv_python(&venv))
        .map_or_else(|| Ok(PathBuf::from("python")), Ok)
}

/// A temp file no other run (in this process or another) writes to.
fn temp_file(prefix: &str) -> PathBuf {
    static RUNS: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{}_{stamp}.txt",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ))
}

fn output_file() -> PathBuf {
    temp_file("v3_produce")
}

fn prompts_temp_file() -> PathBuf {
    temp_file("v3_comfy_prompts")
}

#[derive(Clone, Serialize)]
struct RetrainProgressPayload {
    pct: f64,
    stage: String,
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn v3_produce(
    window: Window,
    count: u32,
    pair_share: f64,
    explore: Option<f64>,
    anti_near: Option<bool>,
    character: Option<String>,
    must: Option<String>,
    ban: Option<String>,
    boost: Option<String>,
    python: Option<String>,
) -> Result<Vec<String>, String> {
    let control = Control {
        character: character.unwrap_or_default(),
        must: must.unwrap_or_default(),
        ban: ban.unwrap_or_default(),
        boost: boost.unwrap_or_default(),
    };
    let explore_val = explore.unwrap_or(0.15).clamp(0.0, 0.5);
    let anti_near_val = anti_near.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        produce(
            count,
            pair_share,
            explore_val,
            anti_near_val,
            &control,
            python.as_deref(),
            |pct| {
                let _ = window.emit("v3-produce-progress", pct);
            },
            |dev| {
                let _ = window.emit("v3-produce-device", dev);
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn v3_retrain_status(python: Option<String>) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let args = ["-m", "v3.lora_retrain", "folders", "--json"];
        run_python_json(python.as_deref(), &args, |_, _| {})
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn v3_mark_sorted_folder(
    folder: String,
    done: bool,
    python: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let flag = if done { "--done" } else { "--undone" };
        let args = ["-m", "v3.lora_retrain", "mark", "--folder", &folder, flag, "--json"];
        run_python_json(python.as_deref(), &args, |_, _| {})
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn v3_retrain_run(
    window: Window,
    device: Option<String>,
    python: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dev = match device.as_deref().map(str::trim) {
            Some("cpu") => "cpu",
            Some("cuda") => "cuda",
            _ => "auto",
        };
        let args = ["-m", "v3.lora_retrain", "train", "--json-progress", "--device", dev];
        run_python_json(python.as_deref(), &args, |pct, stage| {
            let _ = window.emit("v3-retrain-progress", RetrainProgressPayload { pct, stage });
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn v3_retrain_rollback(
    snapshot: String,
    python: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let args = ["-m", "v3.lora_retrain", "rollback", "--snapshot", &snapshot, "--json"];
        run_python_json(python.as_deref(), &args, |_, _| {})
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn v3_comfy_status(
    url: Option<String>,
    python: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut args: Vec<String> = vec![
            "-m".into(),
            "v3.comfy_send".into(),
            "status".into(),
            "--json".into(),
        ];
        if let Some(u) = url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            args.push("--url".into());
            args.push(u.to_string());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_python_json(python.as_deref(), &refs, |_, _| {})
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn v3_comfy_send(
    window: Window,
    prompts: Vec<String>,
    url: Option<String>,
    template: Option<String>,
    subfolder: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    python: Option<String>,
) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cleaned: Vec<&str> = prompts
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Err("No prompts to send to ComfyUI".to_string());
        }
        let tmp = prompts_temp_file();
        std::fs::write(&tmp, cleaned.join("\n"))
            .map_err(|e| format!("failed to write temporary prompts file: {e}"))?;
        let args = build_comfy_send_args(
            &tmp,
            url.as_deref(),
            template.as_deref(),
            subfolder.as_deref(),
            width,
            height,
        );
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let res = run_python_json(python.as_deref(), &refs, |pct, stage| {
            let _ = window.emit("v3-comfy-progress", RetrainProgressPayload { pct, stage });
        });
        let _ = std::fs::remove_file(&tmp);
        res
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Tags fixed as character lock, carried by every prompt, never chosen, and boosted (comma separated).
#[derive(Default)]
struct Control {
    character: String,
    must: String,
    ban: String,
    boost: String,
}

fn require_tools_and_python(python: Option<&str>) -> Result<(PathBuf, PathBuf), String> {
    let tools = tools_dir();
    if !tools.join("v3").join("produce.py").exists() {
        return Err(format!(
            "v3 generator not found under {} (set COMFYVIEW_TOOLS_DIR to the folder holding v3/)",
            tools.display()
        ));
    }
    let py = find_python(python, &tools)?;
    Ok((tools, py))
}

fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn parse_progress_line(line: &str) -> Option<(f64, String)> {
    let rest = line.trim().strip_prefix("PROGRESS ")?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let pct = parts.next()?.trim().parse::<f64>().ok()?;
    let stage = parts.next().unwrap_or("").trim().to_string();
    Some((pct.clamp(0.0, 100.0), stage))
}

fn build_produce_args(
    count: u32,
    pair_share: f64,
    explore: f64,
    anti_near: bool,
    control: &Control,
) -> Vec<String> {
    let mut args = vec![
        "-X".into(),
        "utf8".into(),
        "-W".into(),
        "ignore".into(),
        "-m".into(),
        "v3.produce".into(),
        "--n".into(),
        count.max(1).to_string(),
        "--pair".into(),
        pair_share.clamp(0.0, 1.0).to_string(),
        "--explore".into(),
        explore.clamp(0.0, 0.5).to_string(),
    ];
    if !anti_near {
        args.push("--no-near-penalty".into());
    }
    for (flag, value) in [
        ("--character", &control.character),
        ("--must", &control.must),
        ("--ban", &control.ban),
        ("--boost", &control.boost),
    ] {
        if !value.trim().is_empty() {
            args.push(flag.into());
            args.push(value.trim().to_string());
        }
    }
    args
}

fn build_comfy_send_args(
    prompts_file: &Path,
    url: Option<&str>,
    template: Option<&str>,
    subfolder: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
) -> Vec<String> {
    let mut args = vec![
        "-m".into(),
        "v3.comfy_send".into(),
        "send".into(),
        "--prompts-file".into(),
        prompts_file.to_string_lossy().into_owned(),
        "--json".into(),
        "--json-progress".into(),
    ];
    for (flag, opt) in [
        ("--url", url),
        ("--template", template),
        ("--subfolder", subfolder),
    ] {
        if let Some(v) = opt.map(str::trim).filter(|s| !s.is_empty()) {
            args.push(flag.into());
            args.push(v.to_string());
        }
    }
    if let (Some(w), Some(h)) = (width.filter(|&v| v > 0), height.filter(|&v| v > 0)) {
        args.push("--width".into());
        args.push(w.to_string());
        args.push("--height".into());
        args.push(h.to_string());
    }
    args
}

fn run_python_json(
    python: Option<&str>,
    module_args: &[&str],
    progress: impl Fn(f64, String) + Send + Sync,
) -> Result<serde_json::Value, String> {
    let (tools, py) = require_tools_and_python(python)?;
    let mut command = Command::new(&py);
    command
        .current_dir(&tools)
        .args(["-X", "utf8", "-u", "-W", "ignore"])
        .args(module_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_window(&mut command);

    let mut child = command.spawn().map_err(|e| {
        format!(
            "could not start {}: {e} — set the Python in the v3 tab",
            py.display()
        )
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_text, tail) = std::thread::scope(|s| {
        let out_handle = s.spawn(|| {
            let mut buf = String::new();
            if let Some(mut out) = stdout_pipe {
                let _ = out.read_to_string(&mut buf);
            }
            buf
        });
        let mut tail: Vec<String> = Vec::new();
        if let Some(err) = stderr_pipe {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Some((pct, stage)) = parse_progress_line(&line) {
                    progress(pct, stage);
                    continue;
                }
                tail.push(line);
                if tail.len() > 25 {
                    tail.remove(0);
                }
            }
        }
        (out_handle.join().unwrap_or_default(), tail)
    });

    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("v3 command failed ({status}): {}", tail.join("\n")));
    }
    serde_json::from_str(stdout_text.trim())
        .map_err(|e| format!("invalid JSON from v3 tool: {e}\n{stdout_text}"))
}

fn produce(
    count: u32,
    pair_share: f64,
    explore: f64,
    anti_near: bool,
    control: &Control,
    python: Option<&str>,
    progress: impl Fn(f64),
    on_device: impl Fn(String),
) -> Result<Vec<String>, String> {
    let (tools, python) = require_tools_and_python(python)?;
    let out = output_file();
    let mut command = Command::new(&python);
    command
        .current_dir(&tools)
        .args(build_produce_args(count, pair_share, explore, anti_near, control))
        .arg("--out")
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_window(&mut command);
    let mut child = command.spawn().map_err(|e| format!("could not start {}: {e} — set the Python in the v3 tab", python.display()))?;
    let mut tail: Vec<String> = Vec::new();
    if let Some(err) = child.stderr.take() {
        for line in BufReader::new(err).lines().map_while(Result::ok) {
            if let Some(dev) = line.trim().strip_prefix("DEVICE ") {
                on_device(dev.trim().to_string());
                continue;
            }
            if let Some((done, total)) = line.trim().split_once('/') {
                if let (Ok(d), Ok(t)) = (done.parse::<f64>(), total.parse::<f64>()) {
                    progress((d / t.max(1.0) * 100.0).round());
                    continue;
                }
            }
            tail.push(line);
            if tail.len() > 20 {
                tail.remove(0);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(&out).unwrap_or_default();
    let _ = std::fs::remove_file(&out);
    if !status.success() {
        return Err(format!("the generator stopped ({status}): {}", tail.join("\n")));
    }
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_python_set_in_the_tab_wins_and_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let venv = dir.path().join("env");
        std::fs::create_dir_all(venv.join("Scripts")).unwrap();
        let exe = venv.join("Scripts").join("python.exe");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_python(Some(exe.to_str().unwrap()), dir.path()).unwrap(), exe);
        // The environment's folder is enough.
        assert_eq!(find_python(Some(venv.to_str().unwrap()), dir.path()).unwrap(), exe);
        assert!(find_python(Some(r"Z:\nowhere\python.exe"), dir.path()).is_err());
    }

    #[test]
    fn a_venv_beside_the_tools_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        let exe = tools.join("v3").join(".venv").join("bin").join("python");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        if std::env::var_os("COMFYVIEW_PYTHON").is_none() {
            assert_eq!(find_python(None, &tools).unwrap(), exe);
            assert_eq!(find_python(Some("  "), &tools).unwrap(), exe);
        }
    }

    #[test]
    fn every_run_writes_its_own_file() {
        assert_ne!(output_file(), output_file());
    }

    #[test]
    fn parses_retrain_progress_lines() {
        assert_eq!(
            parse_progress_line("PROGRESS 45 Refining LoRA_keep (DPO)"),
            Some((45.0, "Refining LoRA_keep (DPO)".to_string()))
        );
        assert_eq!(parse_progress_line("PROGRESS 120 Clamped"), Some((100.0, "Clamped".to_string())));
        assert_eq!(parse_progress_line("[LoRA_keep] ep 1: train 3.9"), None);
    }

    #[test]
    fn builds_produce_args_with_character_and_explore() {
        let control = Control {
            character: "hatsune miku, aqua hair".into(),
            must: "classroom".into(),
            ban: "glasses".into(),
            boost: "smile".into(),
        };
        let args = build_produce_args(100, 0.5, 0.2, false, &control);
        assert!(args.windows(2).any(|w| w == ["--character", "hatsune miku, aqua hair"]));
        assert!(args.windows(2).any(|w| w == ["--explore", "0.2"]));
        assert!(args.contains(&"--no-near-penalty".to_string()));
        assert!(args.windows(2).any(|w| w == ["--must", "classroom"]));
    }

    #[test]
    fn builds_comfy_send_args() {
        let p = Path::new("prompts.txt");
        let args = build_comfy_send_args(
            p,
            Some("http://127.0.0.1:8188"),
            Some("C:\\tpl\\sample.png"),
            Some("auto screening/v3auto/{date}"),
            Some(896),
            Some(1152),
        );
        assert!(args.windows(2).any(|w| w == ["--prompts-file", "prompts.txt"]));
        assert!(args.windows(2).any(|w| w == ["--url", "http://127.0.0.1:8188"]));
        assert!(args.windows(2).any(|w| w == ["--template", "C:\\tpl\\sample.png"]));
        assert!(args.windows(2).any(|w| w == ["--subfolder", "auto screening/v3auto/{date}"]));
        assert!(args.windows(2).any(|w| w == ["--width", "896"]));
        assert!(args.windows(2).any(|w| w == ["--height", "1152"]));
        assert!(args.contains(&"--json-progress".to_string()));
    }

    /// Runs the real generator (about half a minute): `cargo test v3gen -- --ignored`.
    #[test]
    #[ignore]
    fn produces_one_prompt_a_line() {
        let seen = std::cell::Cell::new(0.0);
        let lines = produce(10, 0.5, 0.15, true, &Control::default(), None, |p| seen.set(p), |_| {}).expect("generator ran");
        assert_eq!(lines.len(), 10);
        assert!(lines.iter().all(|l| l.starts_with("1girl")));
        assert!(lines.iter().any(|l| l.contains("1boy")));
    }

    #[test]
    #[ignore]
    fn required_tags_are_in_every_prompt() {
        let control = Control {
            character: String::new(),
            must: "classroom".into(),
            ban: "glasses".into(),
            boost: String::new(),
        };
        let lines = produce(4, 0.0, 0.15, true, &control, None, |_| {}, |_| {}).expect("generator ran");
        assert!(lines.iter().all(|l| l.split(", ").any(|t| t == "classroom")));
        assert!(lines.iter().all(|l| !l.split(", ").any(|t| t == "glasses")));
    }
}
