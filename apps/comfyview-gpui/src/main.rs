mod poc_runner;
mod shell;

fn main() {
    let action = match comfyview_gpui::cli::parse_cli_args() {
        Ok(action) => action,
        Err(err) => {
            eprintln!("{err}\n\n{}", comfyview_gpui::cli::usage_text());
            std::process::exit(2);
        }
    };

    if let Some(code) = comfyview_gpui::cli::run_headless_cli(&action) {
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }

    match action {
        comfyview_gpui::cli::CliAction::Poc {
            verify_mode,
            poc_tabs,
            json_out,
        } => {
            let _ = poc_tabs;
            poc_runner::run_poc_mode(verify_mode, json_out);
        }
        comfyview_gpui::cli::CliAction::Gui { open_path } => {
            shell::run_comfy_shell(open_path);
        }
        _ => unreachable!("headless CLI actions handled above"),
    }
}
