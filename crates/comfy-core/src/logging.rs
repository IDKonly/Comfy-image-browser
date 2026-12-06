//! Application logging under `app_data_dir()/app.log` with 10 MB rotation and bounded tail reads.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const LOG_FILE_NAME: &str = "app.log";
pub const LOG_ROTATE_FILE_NAME: &str = "app.log.1";
pub const LOG_ROTATE_BYTES: u64 = 10 * 1024 * 1024;
pub const LOG_TAIL_BYTES: u64 = 64 * 1024;

/// Rotate `app.log` to `app.log.1` when it exceeds [`LOG_ROTATE_BYTES`].
pub fn rotate_log_if_needed(app_data_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(app_data_dir).map_err(|e| e.to_string())?;
    let log_path = app_data_dir.join(LOG_FILE_NAME);
    let rotated_path = app_data_dir.join(LOG_ROTATE_FILE_NAME);
    if std::fs::metadata(&log_path)
        .map(|m| m.len() > LOG_ROTATE_BYTES)
        .unwrap_or(false)
    {
        let _ = std::fs::rename(&log_path, &rotated_path);
    }
    Ok(log_path)
}

/// Initialize global `fern` logging writing to `app_data_dir/app.log` (and stdout).
pub fn init_logging(app_data_dir: &Path) -> Result<PathBuf, String> {
    let log_path = rotate_log_if_needed(app_data_dir)?;
    let file = fern::log_file(&log_path).map_err(|e| e.to_string())?;
    fern::Dispatch::new()
        .format(|out, message, record| {
            out.finish(format_args!(
                "{}[{}][{}] {}",
                chrono::Local::now().format("[%Y-%m-%d][%H:%M:%S]"),
                record.target(),
                record.level(),
                message
            ))
        })
        .level(log::LevelFilter::Debug)
        .chain(std::io::stdout())
        .chain(file)
        .apply()
        .map_err(|e| e.to_string())?;
    Ok(log_path)
}

/// Read the last `max_lines` lines from the trailing 64 KB of `app_data_dir/app.log`.
///
/// UTF-8 safe across arbitrary seek offsets via `String::from_utf8_lossy`, dropping the
/// potentially truncated leading line when the file exceeds 64 KB.
pub fn read_logs(app_data_dir: &Path, max_lines: usize) -> Result<String, String> {
    let path = app_data_dir.join(LOG_FILE_NAME);
    if !path.exists() {
        return Ok("No log file found.".to_string());
    }
    let mut file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let start_pos = len.saturating_sub(LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start_pos))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(LOG_TAIL_BYTES.min(len) as usize);
    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;

    let content = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = content.lines().collect();
    if start_pos > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let start = lines.len().saturating_sub(max_lines);
    Ok(lines[start..].join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn init_logging_rotates_and_writes_in_app_data_dir() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join(LOG_FILE_NAME);
        {
            let f = std::fs::File::create(&log_path).unwrap();
            f.set_len(LOG_ROTATE_BYTES + 128).unwrap();
        }

        let created = init_logging(dir.path()).unwrap();
        assert_eq!(created, log_path);
        assert!(dir.path().join(LOG_ROTATE_FILE_NAME).exists());
        assert!(log_path.exists());

        log::info!("comfy-core logging test marker");
        log::logger().flush();

        let text = read_logs(dir.path(), 100).unwrap();
        assert!(text.contains("comfy-core logging test marker"));
    }

    #[test]
    fn read_logs_handles_missing_and_64kb_tail_with_multibyte_utf8() {
        let dir = tempdir().unwrap();
        assert_eq!(read_logs(dir.path(), 100).unwrap(), "No log file found.");

        let log_path = dir.path().join(LOG_FILE_NAME);
        let mut f = std::fs::File::create(&log_path).unwrap();
        // Write > 64KB with multi-byte UTF-8 characters so the seek lands inside the file
        let line = "2026-11-29 테스트 로그 라인입니다 — alpha beta gamma delta";
        let repeats = (LOG_TAIL_BYTES as usize / line.len()) + 50;
        for i in 0..repeats {
            writeln!(f, "line-{i:05}: {line}").unwrap();
        }
        f.flush().unwrap();

        let tail = read_logs(dir.path(), 5).unwrap();
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].starts_with(&format!("line-{:05}:", repeats - 5)));
        assert!(lines[4].starts_with(&format!("line-{:05}:", repeats - 1)));
    }
}
