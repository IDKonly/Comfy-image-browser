//! Verifies that the built Windows `comfyview-gpui.exe` uses the GUI subsystem
//! (`IMAGE_SUBSYSTEM_WINDOWS_GUI = 2`, preventing console window creation on Explorer launch)
//! while preserving piped `stdout`/`stderr` for headless CLI commands and E2E runners.

#![cfg(target_os = "windows")]

use std::io::Read as _;
use std::path::Path;
use std::process::Command;

const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const PE_HEADER_OFFSET_LOC: usize = 0x3C;
const PE_OPTIONAL_HEADER_OFFSET: usize = 24;
const OPTIONAL_HEADER_SUBSYSTEM_OFFSET: usize = 68;

fn read_pe_subsystem(exe_path: &Path) -> u16 {
    let mut file = std::fs::File::open(exe_path).expect("open compiled comfyview-gpui.exe");
    let mut buf = vec![0u8; 4096];
    let n = file.read(&mut buf).expect("read PE header bytes");
    assert!(
        n >= 128,
        "binary too small to contain PE headers ({n} bytes)"
    );
    assert_eq!(&buf[0..2], b"MZ", "missing DOS MZ signature");

    let pe_offset = u32::from_le_bytes(
        buf[PE_HEADER_OFFSET_LOC..PE_HEADER_OFFSET_LOC + 4]
            .try_into()
            .unwrap(),
    ) as usize;
    assert!(
        pe_offset + PE_OPTIONAL_HEADER_OFFSET + OPTIONAL_HEADER_SUBSYSTEM_OFFSET + 2 <= n,
        "PE optional header exceeds read buffer (pe_offset={pe_offset:#x}, read={n})"
    );
    assert_eq!(
        &buf[pe_offset..pe_offset + 4],
        b"PE\0\0",
        "missing PE signature"
    );

    let opt_offset = pe_offset + PE_OPTIONAL_HEADER_OFFSET;
    let magic = u16::from_le_bytes([buf[opt_offset], buf[opt_offset + 1]]);
    assert!(
        magic == 0x010B || magic == 0x020B,
        "unexpected PE Optional Header magic: {magic:#x}"
    );

    let subsys_offset = opt_offset + OPTIONAL_HEADER_SUBSYSTEM_OFFSET;
    u16::from_le_bytes([buf[subsys_offset], buf[subsys_offset + 1]])
}

#[test]
fn comfyview_exe_uses_windows_gui_subsystem_and_preserves_piped_cli_stdio() {
    let exe = Path::new(env!("CARGO_BIN_EXE_comfyview-gpui"));
    assert!(
        exe.is_file(),
        "expected compiled binary at {}",
        exe.display()
    );

    let subsystem = read_pe_subsystem(exe);
    assert_eq!(
        subsystem, IMAGE_SUBSYSTEM_WINDOWS_GUI,
        "comfyview-gpui.exe must use IMAGE_SUBSYSTEM_WINDOWS_GUI (2) so launching the .exe does not open a terminal window (got {subsystem})"
    );

    let help_out = Command::new(exe)
        .arg("--help")
        .output()
        .expect("spawn comfyview-gpui --help");
    assert!(
        help_out.status.success(),
        "--help exited with {:?}, stderr={}",
        help_out.status,
        String::from_utf8_lossy(&help_out.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(
        help_stdout.contains("ComfyView GPUI") && help_stdout.contains("auto-classify"),
        "piped --help stdout must remain intact under GUI subsystem, got: {help_stdout:?}"
    );

    let bad_out = Command::new(exe)
        .arg("--invalid-nonexistent-flag")
        .output()
        .expect("spawn comfyview-gpui with invalid flag");
    assert_eq!(
        bad_out.status.code(),
        Some(2),
        "unknown flag must exit with code 2"
    );
    let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(
        bad_stderr.contains("Unknown option"),
        "piped stderr must report unknown option, got: {bad_stderr:?}"
    );
}
