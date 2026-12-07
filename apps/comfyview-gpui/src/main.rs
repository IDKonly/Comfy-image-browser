// Use the Windows GUI subsystem (`IMAGE_SUBSYSTEM_WINDOWS_GUI`) for the compiled app binary so
// launching `comfyview-gpui.exe` from Explorer or shortcuts does not open a console window, while
// keeping `cargo test --bin comfyview-gpui` on the console subsystem for test runner output.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod poc_runner;
mod shell;

use std::io::Write as _;

use comfyview_gpui::cli::CliAction;

/// Decide whether non-GUI CLI / diagnostic invocations should attach to an interactive parent
/// console when neither `stdout` nor `stderr` is already redirected to a pipe or file.
fn should_attach_parent_console(parsed: &Result<CliAction, String>) -> bool {
    !matches!(
        parsed,
        Ok(CliAction::Gui { .. })
            | Ok(CliAction::Poc {
                verify_mode: false,
                ..
            })
    )
}

#[cfg(target_os = "windows")]
fn attach_parent_console_if_unredirected() {
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    let invalid = (-1isize) as *mut core::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(nstdhandle: u32) -> *mut core::ffi::c_void;
        fn AttachConsole(dwprocessid: u32) -> i32;
    }

    // Preserve any pipe or file handles redirected by parent runners (E2E `capture_output=True`,
    // `verify.ps1`, shell `>` redirection). Calling `AttachConsole` when handles are already valid
    // would overwrite them with `CONOUT$`.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let err = GetStdHandle(STD_ERROR_HANDLE);
        let out_missing = out.is_null() || out == invalid;
        let err_missing = err.is_null() || err == invalid;
        if out_missing && err_missing {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn main() {
    let parsed = comfyview_gpui::cli::parse_cli_args();
    #[cfg(target_os = "windows")]
    if should_attach_parent_console(&parsed) {
        attach_parent_console_if_unredirected();
    }

    let action = match parsed {
        Ok(action) => action,
        Err(err) => {
            eprintln!("{err}\n\n{}", comfyview_gpui::cli::usage_text());
            let _ = std::io::stderr().flush();
            std::process::exit(2);
        }
    };

    if let Some(code) = comfyview_gpui::cli::run_headless_cli(&action) {
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    match action {
        CliAction::Poc {
            verify_mode,
            poc_tabs,
            json_out,
        } => {
            let _ = poc_tabs;
            poc_runner::run_poc_mode(verify_mode, json_out);
        }
        CliAction::Gui { open_path } => {
            shell::run_comfy_shell(open_path);
        }
        _ => unreachable!("headless CLI actions handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn gui_modes_never_attach_parent_console_while_cli_modes_do() {
        assert!(!should_attach_parent_console(&Ok(CliAction::Gui {
            open_path: None,
        })));
        assert!(!should_attach_parent_console(&Ok(CliAction::Gui {
            open_path: Some(PathBuf::from("C:/images")),
        })));
        assert!(!should_attach_parent_console(&Ok(CliAction::Poc {
            verify_mode: false,
            poc_tabs: true,
            json_out: None,
        })));

        assert!(should_attach_parent_console(&Ok(CliAction::Poc {
            verify_mode: true,
            poc_tabs: false,
            json_out: None,
        })));
        assert!(should_attach_parent_console(&Ok(CliAction::Help)));
        assert!(should_attach_parent_console(&Ok(CliAction::AutoClassify {
            folder: PathBuf::from("C:/images"),
            recursive: false,
        })));
        assert!(should_attach_parent_console(&Err(
            "Unknown option: --bad".to_string()
        )));
    }
}
