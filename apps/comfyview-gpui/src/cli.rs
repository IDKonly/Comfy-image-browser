//! CLI argument parsing and headless subcommand execution (`--help`, `--poc-verify`,
//! `auto-classify`, `move-nsfw`, `batch-crop`, `convert`, `shrink`, and positional GUI launch).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use comfy_core::convert;
use comfy_core::crop::{self, CropRect};
use comfy_core::file_ops;
use comfy_core::nsfw;
use comfy_core::paths::{check_picked_file, normalize_folder_scope, normalize_path};
use comfy_core::scanner;
use comfy_core::shrink;
use prompt_engine::bootstrap::{InstallTarget, RuntimeTier};

use crate::startup::CoreServices;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Poc {
        verify_mode: bool,
        poc_tabs: bool,
        json_out: Option<PathBuf>,
    },
    AutoClassify {
        folder: PathBuf,
        recursive: bool,
    },
    MoveNsfw {
        folder: PathBuf,
        recursive: bool,
    },
    BatchCrop {
        input: PathBuf,
        output_dir: Option<PathBuf>,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        fill: Option<[u8; 3]>,
    },
    Convert {
        inputs: Vec<PathBuf>,
        output_dir: Option<PathBuf>,
        format: String,
        quality: u8,
        lossless: bool,
        delete_original: bool,
    },
    Shrink {
        folder: Option<PathBuf>,
        inputs: Vec<PathBuf>,
        dry_run: bool,
    },
    Lexicon {
        input: PathBuf,
        output: PathBuf,
    },
    AiBootstrap {
        subcommand: AiBootstrapSubcommand,
    },
    Gui {
        open_path: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiBootstrapSubcommand {
    Status,
    Install {
        tier: Option<RuntimeTier>,
        target: InstallTarget,
    },
    Import {
        zips: Vec<PathBuf>,
        target: InstallTarget,
    },
}

pub fn usage_text() -> &'static str {
    "\
ComfyView GPUI

USAGE:
  comfyview-gpui [OPTIONS] [<folder_path>]
  comfyview-gpui <SUBCOMMAND> [OPTIONS]

OPTIONS:
  -h, --help                 Print help information
      --poc-verify           Run Milestone 2.0 GPUI PoC verification suite
      --poc-tabs             Launch Milestone 2.0 PoC showcase window
      --json-out <PATH>      Write --poc-verify JSON report to <PATH>

SUBCOMMANDS:
  auto-classify              Auto-classify images in --folder <dir> [--recursive]
  move-nsfw                  Move NSFW-tagged images in --folder <dir> [--recursive]
  batch-crop                 Crop --input <file> [--output-dir <dir>] --x <px> --y <px> --width <px> --height <px> [--fill <R,G,B>]
  convert                    Convert --input <file>... [--output-dir <dir>] --format <webp|png> [--quality <1-100>] [--lossless] [--delete-original]
  shrink                     Collapse TextQueueLine metadata in [--folder <dir>] [--input <file>...] [--dry-run]
  lexicon, --lexicon         Classify tags from <tags.txt> into JSONL <out.jsonl> via prompt-engine lexicon
"
}

pub fn parse_cli_args() -> Result<CliAction, String> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    parse_cli_args_from(args)
}

pub fn parse_cli_args_from<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(Into::into).collect();
    if items.is_empty() {
        return Ok(CliAction::Gui { open_path: None });
    }
    if items.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(CliAction::Help);
    }

    match items[0].as_str() {
        "auto-classify" => return parse_folder_action(&items[1..], false),
        "move-nsfw" => return parse_folder_action(&items[1..], true),
        "batch-crop" => return parse_batch_crop(&items[1..]),
        "convert" => return parse_convert(&items[1..]),
        "shrink" => return parse_shrink(&items[1..]),
        "lexicon" | "--lexicon" => return parse_lexicon(&items[1..]),
        "ai-bootstrap" => return parse_ai_bootstrap(&items[1..]),
        _ => {}
    }

    let mut verify_mode = false;
    let mut poc_tabs = false;
    let mut json_out = None;
    let mut open_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < items.len() {
        let arg = &items[i];
        if arg == "--poc-verify" {
            verify_mode = true;
        } else if arg == "--poc-tabs" {
            poc_tabs = true;
        } else if arg == "--json-out" {
            i += 1;
            let val = items
                .get(i)
                .ok_or_else(|| "--json-out requires a path".to_string())?;
            json_out = Some(PathBuf::from(val));
        } else if let Some(rest) = arg.strip_prefix("--json-out=") {
            json_out = Some(PathBuf::from(rest));
        } else if arg.starts_with('-') {
            return Err(format!("Unknown option: {arg}"));
        } else if open_path.is_none() {
            open_path = Some(PathBuf::from(arg));
        } else {
            return Err(format!("Unexpected positional argument: {arg}"));
        }
        i += 1;
    }

    if verify_mode || poc_tabs || json_out.is_some() {
        Ok(CliAction::Poc {
            verify_mode,
            poc_tabs,
            json_out,
        })
    } else {
        Ok(CliAction::Gui { open_path })
    }
}

fn parse_folder_action(args: &[String], is_nsfw: bool) -> Result<CliAction, String> {
    let mut folder: Option<PathBuf> = None;
    let mut recursive = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--folder" {
            i += 1;
            let val = args
                .get(i)
                .ok_or_else(|| "--folder requires a directory path".to_string())?;
            folder = Some(PathBuf::from(val));
        } else if let Some(rest) = arg.strip_prefix("--folder=") {
            folder = Some(PathBuf::from(rest));
        } else if arg == "--recursive" || arg == "-r" {
            recursive = true;
        } else if arg.starts_with('-') {
            return Err(format!("Unknown flag: {arg}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            return Err(format!("Unexpected argument: {arg}"));
        }
        i += 1;
    }

    let folder = folder.ok_or_else(|| "Missing required --folder <dir>".to_string())?;
    if is_nsfw {
        Ok(CliAction::MoveNsfw { folder, recursive })
    } else {
        Ok(CliAction::AutoClassify { folder, recursive })
    }
}

fn parse_fill_rgb(raw: &str) -> Result<[u8; 3], String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!("Invalid --fill RGB value: {raw} (expected R,G,B)"));
    }
    let r = parts[0].parse::<u8>().map_err(|e| e.to_string())?;
    let g = parts[1].parse::<u8>().map_err(|e| e.to_string())?;
    let b = parts[2].parse::<u8>().map_err(|e| e.to_string())?;
    Ok([r, g, b])
}

fn parse_batch_crop(args: &[String]) -> Result<CliAction, String> {
    let mut input: Option<PathBuf> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut x: Option<i32> = None;
    let mut y: Option<i32> = None;
    let mut width: Option<i32> = None;
    let mut height: Option<i32> = None;
    let mut fill: Option<[u8; 3]> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        if arg == "--input" {
            input = Some(PathBuf::from(next_val(&mut i, "--input")?));
        } else if let Some(v) = arg.strip_prefix("--input=") {
            input = Some(PathBuf::from(v));
        } else if arg == "--output-dir" {
            output_dir = Some(PathBuf::from(next_val(&mut i, "--output-dir")?));
        } else if let Some(v) = arg.strip_prefix("--output-dir=") {
            output_dir = Some(PathBuf::from(v));
        } else if arg == "--x" {
            x = Some(
                next_val(&mut i, "--x")?
                    .parse::<i32>()
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(v) = arg.strip_prefix("--x=") {
            x = Some(v.parse::<i32>().map_err(|e| e.to_string())?);
        } else if arg == "--y" {
            y = Some(
                next_val(&mut i, "--y")?
                    .parse::<i32>()
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(v) = arg.strip_prefix("--y=") {
            y = Some(v.parse::<i32>().map_err(|e| e.to_string())?);
        } else if arg == "--width" {
            width = Some(
                next_val(&mut i, "--width")?
                    .parse::<i32>()
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(v) = arg.strip_prefix("--width=") {
            width = Some(v.parse::<i32>().map_err(|e| e.to_string())?);
        } else if arg == "--height" {
            height = Some(
                next_val(&mut i, "--height")?
                    .parse::<i32>()
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(v) = arg.strip_prefix("--height=") {
            height = Some(v.parse::<i32>().map_err(|e| e.to_string())?);
        } else if arg == "--fill" {
            fill = Some(parse_fill_rgb(&next_val(&mut i, "--fill")?)?);
        } else if let Some(v) = arg.strip_prefix("--fill=") {
            fill = Some(parse_fill_rgb(v)?);
        } else {
            return Err(format!("Unknown batch-crop argument: {arg}"));
        }
        i += 1;
    }

    Ok(CliAction::BatchCrop {
        input: input.ok_or_else(|| "batch-crop requires --input <file>".to_string())?,
        output_dir,
        x: x.unwrap_or(0),
        y: y.unwrap_or(0),
        width: width.ok_or_else(|| "batch-crop requires --width <px>".to_string())?,
        height: height.ok_or_else(|| "batch-crop requires --height <px>".to_string())?,
        fill,
    })
}

fn parse_convert(args: &[String]) -> Result<CliAction, String> {
    let mut inputs = Vec::new();
    let mut output_dir: Option<PathBuf> = None;
    let mut format: Option<String> = None;
    let mut quality: u8 = 90;
    let mut lossless = false;
    let mut delete_original = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let next_val = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        if arg == "--input" {
            inputs.push(PathBuf::from(next_val(&mut i, "--input")?));
        } else if let Some(v) = arg.strip_prefix("--input=") {
            inputs.push(PathBuf::from(v));
        } else if arg == "--output-dir" {
            output_dir = Some(PathBuf::from(next_val(&mut i, "--output-dir")?));
        } else if let Some(v) = arg.strip_prefix("--output-dir=") {
            output_dir = Some(PathBuf::from(v));
        } else if arg == "--format" {
            format = Some(next_val(&mut i, "--format")?.to_ascii_lowercase());
        } else if let Some(v) = arg.strip_prefix("--format=") {
            format = Some(v.to_ascii_lowercase());
        } else if arg == "--quality" {
            quality = next_val(&mut i, "--quality")?
                .parse::<u8>()
                .map_err(|e| e.to_string())?
                .clamp(1, 100);
        } else if let Some(v) = arg.strip_prefix("--quality=") {
            quality = v.parse::<u8>().map_err(|e| e.to_string())?.clamp(1, 100);
        } else if arg == "--lossless" {
            lossless = true;
        } else if arg == "--delete-original" {
            delete_original = true;
        } else if arg.starts_with('-') {
            return Err(format!("Unknown convert argument: {arg}"));
        } else {
            inputs.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if inputs.is_empty() {
        return Err("convert requires at least one --input <file>".to_string());
    }
    let format = format.ok_or_else(|| "convert requires --format <webp|png>".to_string())?;
    if !matches!(format.as_str(), "webp" | "png") {
        return Err(format!(
            "Unsupported --format: {format} (expected webp or png)"
        ));
    }
    Ok(CliAction::Convert {
        inputs,
        output_dir,
        format,
        quality,
        lossless,
        delete_original,
    })
}

fn parse_shrink(args: &[String]) -> Result<CliAction, String> {
    let mut folder: Option<PathBuf> = None;
    let mut inputs = Vec::new();
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--folder" {
            i += 1;
            let val = args
                .get(i)
                .ok_or_else(|| "--folder requires a directory path".to_string())?;
            folder = Some(PathBuf::from(val));
        } else if let Some(v) = arg.strip_prefix("--folder=") {
            folder = Some(PathBuf::from(v));
        } else if arg == "--input" {
            i += 1;
            let val = args
                .get(i)
                .ok_or_else(|| "--input requires a file path".to_string())?;
            inputs.push(PathBuf::from(val));
        } else if let Some(v) = arg.strip_prefix("--input=") {
            inputs.push(PathBuf::from(v));
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg.starts_with('-') {
            return Err(format!("Unknown shrink argument: {arg}"));
        } else if folder.is_none() {
            folder = Some(PathBuf::from(arg));
        } else {
            inputs.push(PathBuf::from(arg));
        }
        i += 1;
    }

    if folder.is_none() && inputs.is_empty() {
        return Err("shrink requires --folder <dir> or --input <file>".to_string());
    }
    Ok(CliAction::Shrink {
        folder,
        inputs,
        dry_run,
    })
}

fn parse_lexicon(args: &[String]) -> Result<CliAction, String> {
    if args.len() != 2 {
        return Err(
            "lexicon requires exactly 2 paths: --lexicon <tags.txt> <out.jsonl>".to_string(),
        );
    }
    Ok(CliAction::Lexicon {
        input: PathBuf::from(&args[0]),
        output: PathBuf::from(&args[1]),
    })
}

fn parse_bootstrap_tier(raw: &str) -> Result<Option<RuntimeTier>, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(None),
        "cuda" => Ok(Some(RuntimeTier::Cuda)),
        "cpu" => Ok(Some(RuntimeTier::Cpu)),
        other => Err(format!(
            "Invalid --tier `{other}` (expected auto, cuda, or cpu)"
        )),
    }
}

fn parse_bootstrap_target(raw: &str) -> Result<InstallTarget, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "appdata" | "app_data" => Ok(InstallTarget::AppData),
        "portable" | "beside_exe" | "beside-exe" => Ok(InstallTarget::BesideExe),
        other => Err(format!(
            "Invalid --target `{other}` (expected appdata or portable)"
        )),
    }
}

fn parse_ai_bootstrap(args: &[String]) -> Result<CliAction, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("ai-bootstrap requires a subcommand: status | install | import".to_string());
    };
    let rest = &args[1..];
    match sub {
        "status" => {
            for arg in rest {
                if arg != "--json" {
                    return Err(format!("Unknown ai-bootstrap status flag: {arg}"));
                }
            }
            Ok(CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Status,
            })
        }
        "install" => {
            let mut tier: Option<RuntimeTier> = None;
            let mut target = InstallTarget::AppData;
            let mut i = 0;
            while i < rest.len() {
                let arg = &rest[i];
                if arg == "--json" {
                    // JSON output is always emitted
                } else if arg == "--tier" {
                    i += 1;
                    let raw = rest
                        .get(i)
                        .ok_or_else(|| "--tier requires auto|cuda|cpu".to_string())?;
                    tier = parse_bootstrap_tier(raw)?;
                } else if let Some(v) = arg.strip_prefix("--tier=") {
                    tier = parse_bootstrap_tier(v)?;
                } else if arg == "--target" {
                    i += 1;
                    let raw = rest
                        .get(i)
                        .ok_or_else(|| "--target requires appdata|portable".to_string())?;
                    target = parse_bootstrap_target(raw)?;
                } else if let Some(v) = arg.strip_prefix("--target=") {
                    target = parse_bootstrap_target(v)?;
                } else {
                    return Err(format!("Unknown ai-bootstrap install flag: {arg}"));
                }
                i += 1;
            }
            Ok(CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Install { tier, target },
            })
        }
        "import" => {
            let mut zips = Vec::new();
            let mut target = InstallTarget::AppData;
            let mut i = 0;
            while i < rest.len() {
                let arg = &rest[i];
                if arg == "--json" {
                    // JSON output is always emitted
                } else if arg == "--zip" {
                    i += 1;
                    let val = rest
                        .get(i)
                        .cloned()
                        .ok_or_else(|| "--zip requires a file path".to_string())?;
                    zips.push(PathBuf::from(val));
                } else if let Some(v) = arg.strip_prefix("--zip=") {
                    zips.push(PathBuf::from(v));
                } else if arg == "--target" {
                    i += 1;
                    let raw = rest
                        .get(i)
                        .ok_or_else(|| "--target requires appdata|portable".to_string())?;
                    target = parse_bootstrap_target(raw)?;
                } else if let Some(v) = arg.strip_prefix("--target=") {
                    target = parse_bootstrap_target(v)?;
                } else if !arg.starts_with('-') {
                    zips.push(PathBuf::from(arg));
                } else {
                    return Err(format!("Unknown ai-bootstrap import flag: {arg}"));
                }
                i += 1;
            }
            if zips.is_empty() {
                return Err("ai-bootstrap import requires at least one --zip <path>".to_string());
            }
            Ok(CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Import { zips, target },
            })
        }
        other => Err(format!(
            "Unknown ai-bootstrap subcommand `{other}` (expected status, install, or import)"
        )),
    }
}

/// Execute headless CLI actions (`--help`, `auto-classify`, `move-nsfw`, `batch-crop`,
/// `convert`, `shrink`, `lexicon`, `ai-bootstrap`). Returns `None` for GUI / PoC modes.
pub fn run_headless_cli(action: &CliAction) -> Option<i32> {
    match action {
        CliAction::Help => {
            println!("{}", usage_text());
            Some(0)
        }
        CliAction::AutoClassify { folder, recursive } => {
            Some(exec_auto_classify(folder, *recursive))
        }
        CliAction::MoveNsfw { folder, recursive } => Some(exec_move_nsfw(folder, *recursive)),
        CliAction::BatchCrop {
            input,
            output_dir,
            x,
            y,
            width,
            height,
            fill,
        } => Some(exec_batch_crop(
            input,
            output_dir.as_deref(),
            *x,
            *y,
            *width,
            *height,
            *fill,
        )),
        CliAction::Convert {
            inputs,
            output_dir,
            format,
            quality,
            lossless,
            delete_original,
        } => Some(exec_convert(
            inputs,
            output_dir.as_deref(),
            format,
            *quality,
            *lossless,
            *delete_original,
        )),
        CliAction::Shrink {
            folder,
            inputs,
            dry_run,
        } => Some(exec_shrink(folder.as_deref(), inputs, *dry_run)),
        CliAction::Lexicon { input, output } => Some(exec_lexicon(input, output)),
        CliAction::AiBootstrap { subcommand } => Some(exec_ai_bootstrap(subcommand)),
        CliAction::Poc { .. } | CliAction::Gui { .. } => None,
    }
}

fn exec_ai_bootstrap(subcommand: &AiBootstrapSubcommand) -> i32 {
    use prompt_engine::composer::{AiComposerService, ComposerConfig};
    use tokio_util::sync::CancellationToken;

    let app_data_dir = crate::startup::resolve_app_data_dir();
    let cfg = ComposerConfig {
        app_data_dir,
        query_gpu_in_monitor: false,
        ..Default::default()
    };
    let svc = AiComposerService::new(cfg);

    match subcommand {
        AiBootstrapSubcommand::Status => {
            let status = svc.environment_status();
            println!(
                "{}",
                serde_json::to_string_pretty(&status).unwrap_or_default()
            );
            0
        }
        AiBootstrapSubcommand::Install { tier, target } => {
            let env = svc.environment_status();
            let resolved_tier = tier.unwrap_or(env.recommended_tier);
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Failed to create Tokio runtime: {e}");
                    return 1;
                }
            };
            match rt.block_on(svc.bootstrap_from_release(
                resolved_tier,
                *target,
                None,
                CancellationToken::new(),
            )) {
                Ok(res) => {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                    0
                }
                Err(e) => {
                    eprintln!("ai-bootstrap install failed: {e}");
                    1
                }
            }
        }
        AiBootstrapSubcommand::Import { zips, target } => {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("Failed to create Tokio runtime: {e}");
                    return 1;
                }
            };
            match rt.block_on(svc.import_offline_packs(
                zips.clone(),
                *target,
                None,
                CancellationToken::new(),
            )) {
                Ok(res) => {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
                    0
                }
                Err(e) => {
                    eprintln!("ai-bootstrap import failed: {e}");
                    1
                }
            }
        }
    }
}

fn exec_lexicon(input: &Path, output: &Path) -> i32 {
    use std::io::{BufRead, BufReader, BufWriter, Write};

    let app_dir = crate::startup::resolve_app_data_dir();
    let dict = prompt_engine::tagdict::load(&app_dir);

    let in_file = match std::fs::File::open(input) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("lexicon failed to open {}: {err}", input.display());
            return 1;
        }
    };
    let out_file = match std::fs::File::create(output) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("lexicon failed to create {}: {err}", output.display());
            return 1;
        }
    };

    let reader = BufReader::new(in_file);
    let mut writer = BufWriter::new(out_file);
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(err) => {
                eprintln!("lexicon read error: {err}");
                return 1;
            }
        };
        let tag = prompt_engine::tagdict::normalize_tag(line.trim());
        if tag.is_empty() {
            continue;
        }
        let a = prompt_engine::recombine::lexicon::assign(&tag, dict.as_deref());
        let row = serde_json::json!({
            "tag": tag,
            "component": a.component.id(),
            "region": a.region.id(),
            "role": a.role,
            "source": a.source,
        });
        if let Err(err) = writeln!(writer, "{row}") {
            eprintln!("lexicon write error: {err}");
            return 1;
        }
    }
    if let Err(err) = writer.flush() {
        eprintln!("lexicon flush error: {err}");
        return 1;
    }
    0
}

fn run_auto_classify_with_services(
    services: &CoreServices,
    folder: &Path,
    recursive: bool,
) -> Result<file_ops::AutoClassifyResult, String> {
    if !folder.is_dir() {
        return Err(format!("Not a directory: {}", folder.display()));
    }
    let folder_scope = normalize_folder_scope(&folder.to_string_lossy());
    scanner::scan_paths_blocking(&services.db, vec![folder_scope], recursive);
    file_ops::auto_classify(&services.db, folder, recursive)
}

fn run_move_nsfw_with_services(
    services: &CoreServices,
    folder: &Path,
    recursive: bool,
) -> Result<file_ops::NsfwClassifyResult, String> {
    if !folder.is_dir() {
        return Err(format!("Not a directory: {}", folder.display()));
    }
    let folder_scope = normalize_folder_scope(&folder.to_string_lossy());
    scanner::scan_paths_blocking(&services.db, vec![folder_scope], recursive);

    let mut tags = services.settings.get().mobile_server.nsfw_tags;
    if tags.is_empty() {
        tags = nsfw::default_nsfw_tags();
    }
    file_ops::classify_nsfw(&services.db, folder, recursive, &tags)
}

fn exec_auto_classify(folder: &Path, recursive: bool) -> i32 {
    if !folder.is_dir() {
        eprintln!("Not a directory: {}", folder.display());
        return 1;
    }
    let services = match CoreServices::init(true) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Startup failed: {e}");
            return 1;
        }
    };
    match run_auto_classify_with_services(&services, folder, recursive) {
        Ok(res) => {
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("auto-classify failed: {e}");
            1
        }
    }
}

fn exec_move_nsfw(folder: &Path, recursive: bool) -> i32 {
    if !folder.is_dir() {
        eprintln!("Not a directory: {}", folder.display());
        return 1;
    }
    let services = match CoreServices::init(true) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Startup failed: {e}");
            return 1;
        }
    };
    match run_move_nsfw_with_services(&services, folder, recursive) {
        Ok(res) => {
            println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("move-nsfw failed: {e}");
            1
        }
    }
}

fn cleanup_produced_crops(
    produced: &[String],
    default_crop_dir: Option<&Path>,
    default_dir_existed: bool,
) {
    for p in produced {
        let _ = std::fs::remove_file(p);
    }
    if !default_dir_existed {
        if let Some(d) = default_crop_dir {
            let _ = std::fs::remove_dir(d);
        }
    }
}

fn exec_batch_crop(
    input: &Path,
    output_dir: Option<&Path>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    fill: Option<[u8; 3]>,
) -> i32 {
    if width <= 0 || height <= 0 {
        eprintln!("Invalid crop dimensions: {width}x{height} (must be positive)");
        return 1;
    }
    let input_str = input.to_string_lossy().to_string();
    let rects = [CropRect {
        x,
        y,
        width,
        height,
    }];
    let default_crop_dir = input.parent().map(|p| p.join("cropped"));
    let default_dir_existed = default_crop_dir.as_ref().is_some_and(|p| p.exists());

    let produced = match crop::batch_crop(None, &input_str, &rects, fill) {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("batch-crop failed: {e}");
            return 1;
        }
    };

    let final_paths = if let Some(out_dir) = output_dir {
        if let Err(e) = std::fs::create_dir_all(out_dir) {
            eprintln!("Failed to create output dir {}: {e}", out_dir.display());
            cleanup_produced_crops(&produced, default_crop_dir.as_deref(), default_dir_existed);
            return 1;
        }
        let mut relocated = Vec::with_capacity(produced.len());
        for src_str in &produced {
            let src = PathBuf::from(src_str);
            let Some(name) = src.file_name() else {
                continue;
            };
            let dst = out_dir.join(name);
            if let Err(e) = std::fs::rename(&src, &dst) {
                if let Err(copy_err) = std::fs::copy(&src, &dst) {
                    eprintln!(
                        "Failed to move {} -> {}: {e} / {copy_err}",
                        src.display(),
                        dst.display()
                    );
                    cleanup_produced_crops(
                        &produced,
                        default_crop_dir.as_deref(),
                        default_dir_existed,
                    );
                    return 1;
                }
                let _ = std::fs::remove_file(&src);
            }
            relocated.push(normalize_path(&dst.to_string_lossy()));
        }
        if !default_dir_existed {
            if let Some(d) = default_crop_dir {
                let _ = std::fs::remove_dir(&d);
            }
        }
        relocated
    } else {
        produced
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&final_paths).unwrap_or_default()
    );
    0
}

fn exec_convert(
    inputs: &[PathBuf],
    output_dir: Option<&Path>,
    format: &str,
    quality: u8,
    lossless: bool,
    delete_original: bool,
) -> i32 {
    let expected_from = match format {
        "webp" => "png",
        "png" => "webp",
        other => {
            eprintln!("Unsupported format: {other}");
            return 1;
        }
    };
    let effective_lossless = lossless || quality >= 100;
    let paths: Vec<String> = inputs
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();

    let result = if let Some(out_dir) = output_dir {
        if let Err(e) = std::fs::create_dir_all(out_dir) {
            eprintln!("Failed to create output dir {}: {e}", out_dir.display());
            return 1;
        }
        let mut res = convert::ConvertResult::default();
        for src in inputs {
            let ext_ok = src
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(expected_from));
            if !ext_ok {
                res.errors
                    .push(format!("Not a .{expected_from} file: {}", src.display()));
                continue;
            }
            if let Err(e) = check_picked_file(src) {
                res.errors.push(e);
                continue;
            }
            let Some(stem) = src.file_stem() else {
                res.errors
                    .push(format!("Invalid input filename: {}", src.display()));
                continue;
            };
            let dst = out_dir.join(format!("{}.{}", stem.to_string_lossy(), format));
            let dst_norm = normalize_path(&dst.to_string_lossy());
            if dst.exists() {
                res.skipped.push(dst_norm);
                continue;
            }
            let conv_res = match format {
                "webp" => convert::do_convert_to_webp(src, &dst, quality, effective_lossless),
                "png" => convert::do_convert_to_png(src, &dst),
                _ => Err(format!("Unsupported format: {format}")),
            };
            match conv_res {
                Ok(()) => {
                    if delete_original {
                        if let Err(e) = std::fs::remove_file(src) {
                            res.errors.push(format!(
                                "{}: converted, but could not delete original ({e})",
                                src.display()
                            ));
                        }
                    }
                    res.converted.push(dst_norm);
                }
                Err(e) => res.errors.push(format!("{}: {e}", src.display())),
            }
        }
        res
    } else {
        match format {
            "webp" => convert::convert_to_webp_batch(
                None,
                &paths,
                quality,
                effective_lossless,
                delete_original,
            ),
            "png" => convert::convert_to_png_batch(None, &paths, delete_original),
            _ => {
                eprintln!("Unsupported format: {format}");
                return 1;
            }
        }
    };

    println!(
        "{}",
        serde_json::to_string_pretty(&result).unwrap_or_default()
    );
    if result.errors.is_empty() {
        0
    } else {
        1
    }
}

fn collect_pngs_recursive(
    dir: &Path,
    depth: usize,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if depth > 0
                && (name.eq_ignore_ascii_case("_trash") || name.eq_ignore_ascii_case("_keep"))
            {
                continue;
            }
            collect_pngs_recursive(&path, depth + 1, out, seen);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        {
            let norm = normalize_path(&path.to_string_lossy());
            if seen.insert(norm.to_ascii_lowercase()) {
                out.push(norm);
            }
        }
    }
}

fn exec_shrink(folder: Option<&Path>, inputs: &[PathBuf], dry_run: bool) -> i32 {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    if let Some(dir) = folder {
        if !dir.is_dir() {
            eprintln!("Not a directory: {}", dir.display());
            return 1;
        }
        collect_pngs_recursive(dir, 1, &mut paths, &mut seen);
    }
    for input in inputs {
        let norm = normalize_path(&input.to_string_lossy());
        if seen.insert(norm.to_ascii_lowercase()) {
            paths.push(norm);
        }
    }

    let report = shrink::shrink_metadata(&paths, dry_run, |_| {});
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );
    if report.error_count == 0 {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_help_poc_subcommands_and_positional_folder() {
        assert_eq!(parse_cli_args_from(["--help"]).unwrap(), CliAction::Help);
        assert_eq!(parse_cli_args_from(["-h"]).unwrap(), CliAction::Help);
        assert_eq!(
            parse_cli_args_from::<[&str; 0], &str>([]).unwrap(),
            CliAction::Gui { open_path: None }
        );
        assert_eq!(
            parse_cli_args_from(["C:/한글/폴더"]).unwrap(),
            CliAction::Gui {
                open_path: Some(PathBuf::from("C:/한글/폴더"))
            }
        );
        assert_eq!(
            parse_cli_args_from(["--poc-verify", "--json-out", "out.json"]).unwrap(),
            CliAction::Poc {
                verify_mode: true,
                poc_tabs: false,
                json_out: Some(PathBuf::from("out.json"))
            }
        );
        assert_eq!(
            parse_cli_args_from(["auto-classify", "--folder", "D:/imgs", "--recursive"]).unwrap(),
            CliAction::AutoClassify {
                folder: PathBuf::from("D:/imgs"),
                recursive: true
            }
        );
        assert_eq!(
            parse_cli_args_from(["move-nsfw", "--folder", "D:/imgs"]).unwrap(),
            CliAction::MoveNsfw {
                folder: PathBuf::from("D:/imgs"),
                recursive: false
            }
        );
        assert_eq!(
            parse_cli_args_from([
                "batch-crop",
                "--input",
                "a.png",
                "--output-dir",
                "out",
                "--x",
                "10",
                "--y",
                "20",
                "--width",
                "64",
                "--height",
                "64",
            ])
            .unwrap(),
            CliAction::BatchCrop {
                input: PathBuf::from("a.png"),
                output_dir: Some(PathBuf::from("out")),
                x: 10,
                y: 20,
                width: 64,
                height: 64,
                fill: None,
            }
        );
        assert_eq!(
            parse_cli_args_from([
                "convert",
                "--input",
                "a.png",
                "--format",
                "webp",
                "--quality",
                "100",
            ])
            .unwrap(),
            CliAction::Convert {
                inputs: vec![PathBuf::from("a.png")],
                output_dir: None,
                format: "webp".to_string(),
                quality: 100,
                lossless: false,
                delete_original: false,
            }
        );
        assert_eq!(
            parse_cli_args_from(["shrink", "--folder", "D:/pngs", "--dry-run"]).unwrap(),
            CliAction::Shrink {
                folder: Some(PathBuf::from("D:/pngs")),
                inputs: Vec::new(),
                dry_run: true,
            }
        );

        let help = usage_text();
        for required in [
            "auto-classify",
            "move-nsfw",
            "batch-crop",
            "convert",
            "shrink",
            "--poc-verify",
            "--json-out",
            "--poc-tabs",
            "--help",
        ] {
            assert!(help.contains(required), "missing {required} in usage_text");
        }
        assert!(
            !help.contains("ai-bootstrap"),
            "internal ai-bootstrap subcommand must not appear in public --help usage_text"
        );

        assert_eq!(
            parse_cli_args_from(["ai-bootstrap", "status"]).unwrap(),
            CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Status,
            }
        );
        assert_eq!(
            parse_cli_args_from([
                "ai-bootstrap",
                "install",
                "--tier",
                "cuda",
                "--target",
                "portable",
            ])
            .unwrap(),
            CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Install {
                    tier: Some(RuntimeTier::Cuda),
                    target: InstallTarget::BesideExe,
                },
            }
        );
        assert_eq!(
            parse_cli_args_from(["ai-bootstrap", "install", "--tier=auto"]).unwrap(),
            CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Install {
                    tier: None,
                    target: InstallTarget::AppData,
                },
            }
        );
        assert_eq!(
            parse_cli_args_from([
                "ai-bootstrap",
                "import",
                "--target",
                "portable",
                "--zip",
                "pack.zip",
            ])
            .unwrap(),
            CliAction::AiBootstrap {
                subcommand: AiBootstrapSubcommand::Import {
                    zips: vec![PathBuf::from("pack.zip")],
                    target: InstallTarget::BesideExe,
                },
            }
        );
        assert!(parse_cli_args_from(["ai-bootstrap", "install", "--tier", "tpu"]).is_err());
        assert!(parse_cli_args_from(["ai-bootstrap", "install", "--target", "cloud"]).is_err());
    }

    #[test]
    fn cli_auto_classify_and_move_nsfw_preindex_cold_folder() {
        let app_dir = tempfile::tempdir().unwrap();
        let lib_dir = tempfile::tempdir().unwrap();
        let svc = CoreServices::init_in_dir(app_dir.path().to_path_buf(), false).unwrap();

        // Create a PNG with an NSFW keyword in its filename (so move-nsfw catches it after pre-index)
        let nsfw_img = lib_dir.path().join("nsfw_test_image.png");
        let sfw_img = lib_dir.path().join("safe_landscape.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]))
            .save(&nsfw_img)
            .unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 50, 60, 255]))
            .save(&sfw_img)
            .unwrap();

        let auto_res = run_auto_classify_with_services(&svc, lib_dir.path(), false).unwrap();
        assert_eq!(auto_res.total_moved, 0);

        let nsfw_res = run_move_nsfw_with_services(&svc, lib_dir.path(), false).unwrap();
        assert_eq!(nsfw_res.scanned, 2);
        assert_eq!(nsfw_res.moved, 1);
        assert!(lib_dir.path().join("nsfw/nsfw_test_image.png").exists());
        assert!(sfw_img.exists());
    }

    fn png_crc32(kind: &[u8; 4], data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in kind.iter().chain(data.iter()) {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        !crc
    }

    fn build_png_text_chunk(key: &str, value: &str) -> Vec<u8> {
        let mut data = Vec::with_capacity(key.len() + 5 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        let kind: &[u8; 4] = if value.is_ascii() {
            data.extend_from_slice(value.as_bytes());
            b"tEXt"
        } else {
            data.extend_from_slice(&[0, 0, 0, 0]);
            data.extend_from_slice(value.as_bytes());
            b"iTXt"
        };
        let crc = png_crc32(kind, &data);
        let mut chunk = Vec::with_capacity(12 + data.len());
        chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
        chunk.extend_from_slice(kind);
        chunk.extend_from_slice(&data);
        chunk.extend_from_slice(&crc.to_be_bytes());
        chunk
    }

    fn write_png_with_chunks(path: &Path, w: u32, h: u32, chunks: &[(&str, &str)]) {
        let mut img = image::RgbaImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = image::Rgba([
                ((x * 5 + y * 3) & 0xff) as u8,
                ((x * 11 + y * 7) & 0xff) as u8,
                ((x * 13 + y * 17) & 0xff) as u8,
                255,
            ]);
        }
        let mut raw = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        // Insert text chunks right after PNG signature (8) + IHDR chunk (25) = offset 33.
        assert_eq!(&raw[12..16], b"IHDR");
        let mut out = Vec::with_capacity(raw.len() + 512);
        out.extend_from_slice(&raw[..33]);
        for (k, v) in chunks {
            out.extend_from_slice(&build_png_text_chunk(k, v));
        }
        out.extend_from_slice(&raw[33..]);
        std::fs::write(path, out).unwrap();
    }

    fn extract_png_idat_bytes(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut pos = 8usize;
        while pos + 12 <= bytes.len() {
            let len =
                u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            let kind = &bytes[pos + 4..pos + 8];
            let data_start = pos + 8;
            let data_end = data_start + len;
            if kind == b"IDAT" {
                out.extend_from_slice(&bytes[data_start..data_end]);
            }
            pos = data_end + 4;
        }
        out
    }

    #[test]
    fn cli_batch_crop_oob_output_dir_zero_dims_and_failure_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.png");
        write_png_with_chunks(&src, 64, 64, &[]);
        let src_img = image::open(&src).unwrap().to_rgba8();

        // 1. Out-of-bounds negative origin (-16, -16) -> 96x96 with custom fill in --output-dir
        let out_dir = dir.path().join("crops_out");
        let code = run_headless_cli(&CliAction::BatchCrop {
            input: src.clone(),
            output_dir: Some(out_dir.clone()),
            x: -16,
            y: -16,
            width: 96,
            height: 96,
            fill: Some([12, 34, 56]),
        });
        assert_eq!(code, Some(0));
        assert!(!dir.path().join("cropped").exists());

        let out_files: Vec<PathBuf> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        assert_eq!(out_files.len(), 1);
        let cropped = image::open(&out_files[0]).unwrap().to_rgba8();
        assert_eq!(cropped.dimensions(), (96, 96));
        assert_eq!(*cropped.get_pixel(0, 0), image::Rgba([12, 34, 56, 255]));
        assert_eq!(*cropped.get_pixel(16, 16), *src_img.get_pixel(0, 0));

        // 2. Zero dimensions must fail cleanly and create zero PNGs
        let err_out = dir.path().join("err_out");
        let code_zero = run_headless_cli(&CliAction::BatchCrop {
            input: src.clone(),
            output_dir: Some(err_out.clone()),
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            fill: None,
        });
        assert_eq!(code_zero, Some(1));
        assert!(!err_out.exists());
        assert!(!dir.path().join("cropped").exists());

        // 3. If output_dir creation fails (e.g., points to an existing regular file), clean up produced files
        let blocker_file = dir.path().join("not_a_dir");
        std::fs::write(&blocker_file, b"file").unwrap();
        let code_fail = run_headless_cli(&CliAction::BatchCrop {
            input: src,
            output_dir: Some(blocker_file),
            x: 0,
            y: 0,
            width: 16,
            height: 16,
            fill: None,
        });
        assert_eq!(code_fail, Some(1));
        assert!(
            !dir.path().join("cropped").exists(),
            "temporary cropped dir and produced files must be cleaned up on output-dir failure"
        );
    }

    #[test]
    fn cli_convert_quality_100_lossless_exif_skip_existing_and_reject_bad_ext() {
        let dir = tempfile::tempdir().unwrap();
        let params = "1girl, 별빛, smile\nNegative prompt: blurry\nSteps: 24";
        let a_png = dir.path().join("a.png");
        let b_png = dir.path().join("b.png");
        let txt = dir.path().join("notes.txt");
        write_png_with_chunks(&a_png, 32, 32, &[("parameters", params)]);
        write_png_with_chunks(&b_png, 16, 16, &[]);
        std::fs::write(&txt, b"not an image").unwrap();

        let out_dir = dir.path().join("webp_out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let existing_b = out_dir.join("b.webp");
        std::fs::write(&existing_b, b"do-not-overwrite").unwrap();

        // --quality 100 promotes to lossless VP8L, preserves UTF-8 EXIF, skips existing b.webp
        let code = run_headless_cli(&CliAction::Convert {
            inputs: vec![a_png.clone(), b_png],
            output_dir: Some(out_dir.clone()),
            format: "webp".to_string(),
            quality: 100,
            lossless: false,
            delete_original: false,
        });
        assert_eq!(code, Some(0));

        let a_webp = out_dir.join("a.webp");
        let webp_bytes = std::fs::read(&a_webp).unwrap();
        assert!(webp_bytes.windows(4).any(|w| w == b"VP8L"));
        let exif =
            comfy_core::metadata::extract_webp_exif_bytes(&webp_bytes).expect("EXIF present");
        let (_, _, restored_params) = convert::extract_exif_meta(exif);
        assert_eq!(restored_params, params);
        assert_eq!(std::fs::read(&existing_b).unwrap(), b"do-not-overwrite");

        // Wrong source extension in --output-dir mode must fail cleanly (exit 1)
        let bad_code = run_headless_cli(&CliAction::Convert {
            inputs: vec![txt],
            output_dir: Some(out_dir),
            format: "webp".to_string(),
            quality: 85,
            lossless: false,
            delete_original: false,
        });
        assert_eq!(bad_code, Some(1));
    }

    #[test]
    fn cli_shrink_dry_run_preserves_bytes_mtime_skips_trash_and_apply_collapses_queue() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let trash_dir = root.join("_Trash");
        std::fs::create_dir_all(&trash_dir).unwrap();

        let mut big_queue = String::new();
        for i in 0..80 {
            big_queue.push_str(&format!("prompt line number {i} with extra tags\n"));
        }
        let prompt_json = serde_json::json!({
            "1": {
                "class_type": "TextQueueLine",
                "inputs": { "text": big_queue, "index": 4 }
            }
        })
        .to_string();
        let params = "1girl, silver hair\nNegative prompt: lowres\nSteps: 20";

        let target_png = root.join("queued.png");
        let trash_png = trash_dir.join("in_trash.png");
        let plain_png = root.join("no_queue.png");
        write_png_with_chunks(
            &target_png,
            32,
            32,
            &[("parameters", params), ("prompt", &prompt_json)],
        );
        write_png_with_chunks(
            &trash_png,
            32,
            32,
            &[("parameters", params), ("prompt", &prompt_json)],
        );
        write_png_with_chunks(&plain_png, 16, 16, &[("parameters", params)]);

        let old_stamp =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        for p in [&target_png, &trash_png, &plain_png] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_accessed(old_stamp)
                        .set_modified(old_stamp),
                )
                .unwrap();
        }

        let orig_bytes = std::fs::read(&target_png).unwrap();
        let orig_idat = extract_png_idat_bytes(&orig_bytes);
        let trash_orig_bytes = std::fs::read(&trash_png).unwrap();

        // 1. Dry run leaves every byte and mtime untouched
        let dry_code = run_headless_cli(&CliAction::Shrink {
            folder: Some(root.to_path_buf()),
            inputs: Vec::new(),
            dry_run: true,
        });
        assert_eq!(dry_code, Some(0));
        assert_eq!(std::fs::read(&target_png).unwrap(), orig_bytes);
        assert_eq!(
            std::fs::metadata(&target_png).unwrap().modified().unwrap(),
            old_stamp
        );

        // 2. Apply shrinks target_png, preserves IDAT & mtime, ignores _Trash, tolerates NoQueueNode
        let apply_code = run_headless_cli(&CliAction::Shrink {
            folder: Some(root.to_path_buf()),
            inputs: Vec::new(),
            dry_run: false,
        });
        assert_eq!(apply_code, Some(0));

        let shrunk_bytes = std::fs::read(&target_png).unwrap();
        assert!(shrunk_bytes.len() < orig_bytes.len());
        assert_eq!(extract_png_idat_bytes(&shrunk_bytes), orig_idat);
        assert_eq!(
            std::fs::metadata(&target_png).unwrap().modified().unwrap(),
            old_stamp
        );
        let (_, restored_prompt, _) = convert::extract_png_meta(&shrunk_bytes);
        assert!(restored_prompt.contains("1girl, silver hair"));
        assert!(!restored_prompt.contains("prompt line number 79"));

        // _Trash must not be touched
        assert_eq!(std::fs::read(&trash_png).unwrap(), trash_orig_bytes);
    }

    #[test]
    fn parse_and_exec_lexicon_writes_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("tags.txt");
        let dst = dir.path().join("out.jsonl");
        std::fs::write(&src, "1girl\nwhite dress\nstarry sky\n").unwrap();

        let action =
            parse_cli_args_from(["--lexicon", src.to_str().unwrap(), dst.to_str().unwrap()])
                .unwrap();
        assert_eq!(
            action,
            CliAction::Lexicon {
                input: src.clone(),
                output: dst.clone(),
            }
        );

        let code = run_headless_cli(&action);
        assert_eq!(code, Some(0));
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&dst)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["tag"], "1girl");
        assert!(lines[0]["component"].as_str().is_some());
        assert_eq!(lines[1]["tag"], "white dress");
        assert_eq!(lines[1]["component"], "clothing");
    }
}
