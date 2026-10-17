//! The v3 prompt generator (`tools/v3/produce.py`), run from the app.
//!
//! The generator is a small language model inside a scene compiler, chosen over three blind rounds
//! the user sorted (2026-10-13..15). Rewriting it in Rust would mean a second implementation to
//! keep in step with the one that was measured, so the app runs the measured one: a Python
//! process, CPU only (it must not take video memory from ComfyUI), writing one prompt a line to a
//! temp file. Its progress lines (`k/n` on stderr) become `v3-produce-progress` events.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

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
fn output_file() -> PathBuf {
    static RUNS: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "v3_produce_{}_{}_{stamp}.txt",
        std::process::id(),
        RUNS.fetch_add(1, Ordering::Relaxed)
    ))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn v3_produce(
    window: Window,
    count: u32,
    pair_share: f64,
    cards: bool,
    must: Option<String>,
    ban: Option<String>,
    boost: Option<String>,
    python: Option<String>,
) -> Result<Vec<String>, String> {
    let control = Control {
        must: must.unwrap_or_default(),
        ban: ban.unwrap_or_default(),
        boost: boost.unwrap_or_default(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        produce(count, pair_share, cards, &control, python.as_deref(), |pct| {
            let _ = window.emit("v3-produce-progress", pct);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Tags every prompt must carry, must not carry, and is pushed towards (comma separated, as written in prompts).
#[derive(Default)]
struct Control {
    must: String,
    ban: String,
    boost: String,
}

fn produce(
    count: u32,
    pair_share: f64,
    cards: bool,
    control: &Control,
    python: Option<&str>,
    progress: impl Fn(f64),
) -> Result<Vec<String>, String> {
    let tools = tools_dir();
    if !tools.join("v3").join("produce.py").exists() {
        return Err(format!(
            "v3 generator not found under {} (set COMFYVIEW_TOOLS_DIR to the folder holding v3/)",
            tools.display()
        ));
    }
    let python = find_python(python, &tools)?;
    let out = output_file();
    let mut command = Command::new(&python);
    command
        .current_dir(&tools)
        .args(["-X", "utf8", "-W", "ignore", "-m", "v3.produce"])
        .args([
            "--n",
            &count.max(1).to_string(),
            "--pair",
            &pair_share.clamp(0.0, 1.0).to_string(),
        ])
        .arg("--out")
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if cards {
        command.arg("--cards");
    }
    for (flag, value) in [
        ("--must", &control.must),
        ("--ban", &control.ban),
        ("--boost", &control.boost),
    ] {
        if !value.trim().is_empty() {
            command.arg(flag).arg(value.trim());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|e| format!("could not start {}: {e} — set the Python in the v3 tab", python.display()))?;
    let mut tail: Vec<String> = Vec::new();
    if let Some(err) = child.stderr.take() {
        for line in BufReader::new(err).lines().map_while(Result::ok) {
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

    /// Runs the real generator (about half a minute): `cargo test v3gen -- --ignored`.
    #[test]
    #[ignore]
    fn produces_one_prompt_a_line() {
        let seen = std::cell::Cell::new(0.0);
        let lines = produce(10, 0.5, false, &Control::default(), None, |p| seen.set(p)).expect("generator ran");
        assert_eq!(lines.len(), 10);
        assert!(lines.iter().all(|l| l.starts_with("1girl")));
        assert!(lines.iter().any(|l| l.contains("1boy")));
    }

    #[test]
    #[ignore]
    fn required_tags_are_in_every_prompt() {
        let control = Control {
            must: "classroom".into(),
            ban: "glasses".into(),
            boost: String::new(),
        };
        let lines = produce(4, 0.0, false, &control, None, |_| {}).expect("generator ran");
        assert!(lines.iter().all(|l| l.split(", ").any(|t| t == "classroom")));
        assert!(lines.iter().all(|l| !l.split(", ").any(|t| t == "glasses")));
    }
}
