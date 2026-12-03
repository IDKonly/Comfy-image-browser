//! Pure-Rust V3 training log, job queue, supervisor lock, and GPU monitor.
//!
//! Replaces `tools/v3/status.py` without spawning PowerShell.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::traits::EngineError;
use crate::v3_store::{job_counts, v3_db_path, JobCount};

const PATIENCE: u32 = 10;

static EPOCH_RX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"epoch (\d+)( \(pretraining\))?(?: on (\w+))?: train ([\d.]+)\s+held out ([\d.]+) \(perplexity (\d+)\)(\s+best)?",
    )
    .unwrap()
});

/// Single parsed epoch line from a `retrain*.log` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpochSample {
    pub epoch: u32,
    pub pretraining: bool,
    pub device: Option<String>,
    pub train_loss: f64,
    pub held_out_loss: f64,
    pub perplexity: u64,
    pub is_best: bool,
}

/// Lifecycle state derived from a training log file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrainingState {
    Waiting,
    RunningOrPaused,
    WaitingToPromote,
    Completed,
    Promoted,
}

/// Parsed summary of a `retrain*.log` file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetrainLogSummary {
    pub file_name: String,
    pub state: TrainingState,
    pub latest: Option<EpochSample>,
    pub best_finetune: Option<EpochSample>,
    pub epochs_since_best: Option<u32>,
    pub patience: u32,
    pub modified_at: Option<f64>,
}

/// Aggregated `v3.sqlite` `job` table counts (including `'failed'`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSummary {
    pub rows: Vec<JobCount>,
    pub by_status: BTreeMap<String, i64>,
    pub total: i64,
    pub pending: i64,
    pub running: i64,
    pub done: i64,
    pub failed: i64,
}

/// Non-blocking status of `supervise.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorLockStatus {
    Missing,
    Unlocked,
    Locked,
    Unknown,
}

/// Optional GPU telemetry from `nvidia-smi`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuTelemetry {
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
    pub utilization_pct: u32,
}

/// Combined pure-Rust monitor snapshot for V3.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorSnapshot {
    pub logs: Vec<RetrainLogSummary>,
    pub jobs: JobSummary,
    pub supervisor_lock: SupervisorLockStatus,
    pub gpu: Option<GpuTelemetry>,
}

/// Parse `EPOCH` progress and lifecycle markers from a `retrain*.log` text payload.
pub fn parse_retrain_log(
    file_name: &str,
    raw_text: &str,
    modified_at: Option<f64>,
) -> RetrainLogSummary {
    let clean = raw_text.replace('\0', "");
    let mut samples = Vec::new();
    for cap in EPOCH_RX.captures_iter(&clean) {
        let Some(epoch) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) else {
            continue;
        };
        let pretraining = cap.get(2).is_some();
        let device = cap.get(3).map(|m| m.as_str().to_string());
        let Some(train_loss) = cap.get(4).and_then(|m| m.as_str().parse::<f64>().ok()) else {
            continue;
        };
        let Some(held_out_loss) = cap.get(5).and_then(|m| m.as_str().parse::<f64>().ok()) else {
            continue;
        };
        let Some(perplexity) = cap.get(6).and_then(|m| m.as_str().parse::<u64>().ok()) else {
            continue;
        };
        let is_best = cap.get(7).is_some();
        samples.push(EpochSample {
            epoch,
            pretraining,
            device,
            train_loss,
            held_out_loss,
            perplexity,
            is_best,
        });
    }

    let latest = samples.last().cloned();
    let best_finetune = samples
        .iter()
        .filter(|s| !s.pretraining)
        .min_by(|a, b| {
            a.held_out_loss
                .partial_cmp(&b.held_out_loss)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned();

    let epochs_since_best = match (&latest, &best_finetune) {
        (Some(l), Some(b)) if l.epoch >= b.epoch => Some(l.epoch - b.epoch),
        _ => None,
    };

    let state = if clean.contains("the new model is in use") {
        TrainingState::Promoted
    } else if clean.contains("another training still writes") {
        TrainingState::WaitingToPromote
    } else if clean.contains("stopped; best epoch") || clean.trim_end().ends_with("done") {
        TrainingState::Completed
    } else if samples.is_empty() && clean.trim().is_empty() {
        TrainingState::Waiting
    } else {
        TrainingState::RunningOrPaused
    };

    RetrainLogSummary {
        file_name: file_name.to_string(),
        state,
        latest,
        best_finetune,
        epochs_since_best,
        patience: PATIENCE,
        modified_at,
    }
}

/// Discover and parse all `retrain*.log` files inside `data_dir`.
pub fn read_retrain_logs(data_dir: &Path) -> Result<Vec<RetrainLogSummary>, EngineError> {
    let mut out = Vec::new();
    if !data_dir.is_dir() {
        return Ok(out);
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(data_dir)? {
        let entry = entry?;
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("retrain") && lower.ends_with(".log") {
            names.push((name, entry.path()));
        }
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in names {
        let bytes = fs::read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        let modified_at = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64());
        out.push(parse_retrain_log(&name, &text, modified_at));
    }
    Ok(out)
}

/// Summarize `v3.sqlite` `job` counts grouped by `(kind, status)` (including `'failed'`).
pub fn summarize_jobs(con: &Connection) -> Result<JobSummary, EngineError> {
    let rows = job_counts(con)?;
    let mut summary = JobSummary {
        rows: rows.clone(),
        ..Default::default()
    };
    for r in rows {
        *summary.by_status.entry(r.status.clone()).or_insert(0) += r.count;
        summary.total += r.count;
        match r.status.as_str() {
            "pending" => summary.pending += r.count,
            "running" => summary.running += r.count,
            "done" => summary.done += r.count,
            "failed" => summary.failed += r.count,
            _ => {}
        }
    }
    Ok(summary)
}

/// Open `v3.sqlite` read-only (if present) and summarize all job counts.
pub fn read_job_summary(data_dir: &Path) -> Result<JobSummary, EngineError> {
    let db_path = v3_db_path(data_dir);
    if !db_path.exists() {
        return Ok(JobSummary::default());
    }
    let con = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| EngineError::Db(e.to_string()))?;
    con.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| EngineError::Db(e.to_string()))?;
    summarize_jobs(&con)
}

/// Non-blocking check of `<data_dir>/supervise.lock` without creating it when absent.
pub fn check_supervisor_lock(data_dir: &Path) -> SupervisorLockStatus {
    let lock_path = data_dir.join("supervise.lock");
    if !lock_path.exists() {
        return SupervisorLockStatus::Missing;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        // On Windows, a lock held with exclusive sharing may fail open with sharing violation.
        return match File::open(&lock_path) {
            Ok(_) => SupervisorLockStatus::Unknown,
            Err(_) => SupervisorLockStatus::Locked,
        };
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            SupervisorLockStatus::Unlocked
        }
        Err(TryLockError::WouldBlock) => SupervisorLockStatus::Locked,
        Err(_) => SupervisorLockStatus::Unknown,
    }
}

/// Parse `nvidia-smi --query-gpu=memory.used,memory.total,utilization.gpu --format=csv,noheader,nounits` output.
pub fn parse_nvidia_smi_csv(stdout: &str) -> Option<GpuTelemetry> {
    let line = stdout.lines().find(|l| !l.trim().is_empty())?;
    let parts: Vec<&str> = line.split(',').map(str::trim).collect();
    if parts.len() < 3 {
        return None;
    }
    let memory_used_mb = parts[0].parse::<u64>().ok()?;
    let memory_total_mb = parts[1].parse::<u64>().ok()?;
    let utilization_pct = parts[2].parse::<u32>().ok()?;
    Some(GpuTelemetry {
        memory_used_mb,
        memory_total_mb,
        utilization_pct,
    })
}

/// Run `nvidia-smi` directly with `CREATE_NO_WINDOW` (zero PowerShell), returning `None` if unavailable.
pub fn query_nvidia_smi() -> Option<GpuTelemetry> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=memory.used,memory.total,utilization.gpu",
        "--format=csv,noheader,nounits",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_nvidia_smi_csv(&text)
}

/// Collect a full pure-Rust monitor snapshot for `data_dir`.
pub fn collect_monitor_snapshot(
    data_dir: &Path,
    query_gpu: bool,
) -> Result<MonitorSnapshot, EngineError> {
    let _now = SystemTime::now();
    let logs = read_retrain_logs(data_dir)?;
    let jobs = read_job_summary(data_dir)?;
    let supervisor_lock = check_supervisor_lock(data_dir);
    let gpu = if query_gpu { query_nvidia_smi() } else { None };
    Ok(MonitorSnapshot {
        logs,
        jobs,
        supervisor_lock,
        gpu,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3_store::open_v3_db;
    use rusqlite::params;

    #[test]
    fn parses_retrain_log_epochs_best_and_states() {
        let log_text = "\
\0epoch 1 (pretraining) on cuda: train 4.210 held out 4.100 (perplexity 60)\n\
epoch 1 on cuda: train 3.800 held out 3.650 (perplexity 38) best\n\
epoch 2 on cuda: train 3.500 held out 3.700 (perplexity 40)\n\
epoch 3 on cuda: train 3.300 held out 3.680 (perplexity 39)\n\
the new model is in use\n";

        let parsed = parse_retrain_log("retrain.log", log_text, Some(1234.0));
        assert_eq!(parsed.state, TrainingState::Promoted);
        let latest = parsed.latest.unwrap();
        assert_eq!(latest.epoch, 3);
        assert!(!latest.pretraining);
        assert_eq!(latest.device.as_deref(), Some("cuda"));
        assert_eq!(latest.perplexity, 39);

        let best = parsed.best_finetune.unwrap();
        assert_eq!(best.epoch, 1);
        assert!((best.held_out_loss - 3.650).abs() < 1e-6);
        assert_eq!(parsed.epochs_since_best, Some(2));
    }

    #[test]
    fn parses_completed_and_waiting_log_states() {
        let completed = parse_retrain_log(
            "retrain_next.log",
            "epoch 5: train 3.1 held out 3.2 (perplexity 24)\nstopped; best epoch 5\n",
            None,
        );
        assert_eq!(completed.state, TrainingState::Completed);

        let waiting = parse_retrain_log("retrain_danbooru.log", "", None);
        assert_eq!(waiting.state, TrainingState::Waiting);
    }

    #[test]
    fn summarizes_v3_sqlite_jobs_including_failed() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("v3.sqlite");
        let con = open_v3_db(&db_path).unwrap();
        for (id, kind, status) in [
            ("j1", "render", "pending"),
            ("j2", "render", "running"),
            ("j3", "render", "done"),
            ("j4", "render", "failed"),
            ("j5", "tag", "failed"),
            ("j6", "tag", "done"),
        ] {
            con.execute(
                "INSERT INTO job(id, kind, payload, status) VALUES (?1, ?2, '{}', ?3)",
                params![id, kind, status],
            )
            .unwrap();
        }
        drop(con);

        let summary = read_job_summary(dir.path()).unwrap();
        assert_eq!(summary.total, 6);
        assert_eq!(summary.pending, 1);
        assert_eq!(summary.running, 1);
        assert_eq!(summary.done, 2);
        assert_eq!(summary.failed, 2);
        assert_eq!(summary.by_status.get("failed"), Some(&2));
    }

    #[test]
    fn supervisor_lock_detects_missing_unlocked_and_locked() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            check_supervisor_lock(dir.path()),
            SupervisorLockStatus::Missing
        );

        let lock_path = dir.path().join("supervise.lock");
        let f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        f.try_lock().unwrap();
        // While `f` holds the exclusive lock, monitor must report Locked without blocking.
        let locked_status = check_supervisor_lock(dir.path());
        assert_eq!(locked_status, SupervisorLockStatus::Locked);
        f.unlock().unwrap();
        drop(f);

        assert_eq!(
            check_supervisor_lock(dir.path()),
            SupervisorLockStatus::Unlocked
        );
    }

    #[test]
    fn parses_nvidia_smi_csv_line() {
        let gpu = parse_nvidia_smi_csv("2048, 12282, 42\n").unwrap();
        assert_eq!(gpu.memory_used_mb, 2048);
        assert_eq!(gpu.memory_total_mb, 12282);
        assert_eq!(gpu.utilization_pct, 42);
        assert!(parse_nvidia_smi_csv("bad").is_none());
    }
}
