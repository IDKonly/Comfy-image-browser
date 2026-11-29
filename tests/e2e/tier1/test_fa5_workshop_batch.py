"""Tier 1 E2E tests for FA5: Prompt Studio — Wildcard Workshop & Batch Mode.

Also hosts shared FA5/FA6 Rust (`crates/prompt-engine`) and Vitest probe helpers
so no extra module files are created under `tests/e2e/`.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e.fixtures.generator import make_a1111_png, make_comfy_png
from tests.e2e.fixtures.sample_prompts import (
    NSFW_PROMPTS,
    SFW_PROMPTS,
    WORKSHOP_RULES,
)
from tests.e2e.lib.targets import TargetNotReadyError, TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, e2e_test


# ---------------------------------------------------------------------------
# Shared FA5/FA6 Probe Helpers (Rust `crates/prompt-engine` + Vitest/jsdom)
# ---------------------------------------------------------------------------

_M12_CONTRACT_MARKERS: tuple[str, ...] = (
    "WildcardFilter",
    "WorkshopBatchConfig",
    "TaxonomyPreset",
    "RecombineOptions",
    "compute_reach",
    "run_workshop_batch",
)


def _strip_rust_comments_and_strings(source: str) -> str:
    """Strip Rust `//` and nested `/* */` comments and string literals."""
    out: list[str] = []
    n = len(source)
    i = 0
    char_lit_re = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])'")
    raw_str_re = re.compile(r"(?<![A-Za-z0-9_])(?:b|c)?r(#*)\"")

    while i < n:
        ch = source[i]

        # Line comment: // ... \n
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            nl = source.find("\n", i + 2)
            if nl == -1:
                break
            out.append("\n")
            i = nl + 1
            continue

        # Block comment (supports Rust nesting): /* ... */
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            out.append(" ")
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
            continue

        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        raw_m = raw_str_re.match(source, i)
        if raw_m:
            hashes = raw_m.group(1)
            end_delim = '"' + hashes
            end_idx = source.find(end_delim, raw_m.end())
            out.append('""')
            if end_idx == -1:
                break
            i = end_idx + len(end_delim)
            continue

        # Char literal (must precede string check so `'"'` does not open a string)
        if ch == "'":
            cm = char_lit_re.match(source, i)
            if cm:
                out.append(" ")
                i = cm.end()
                continue

        # Normal / byte / C string literal: "..."
        if ch == '"':
            i += 1
            while i < n:
                if source[i] == "\\":
                    i += 2
                elif source[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            out.append('""')
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def _prompt_engine_has_m12_implementation(crate_dir: Path) -> tuple[bool, str]:
    """Return (ready, reason) checking whether crates/prompt-engine progressed past M0 stub."""
    src_dir = crate_dir / "src"
    if not src_dir.is_dir():
        return False, f"Missing source directory {src_dir}"

    rs_files = sorted(src_dir.rglob("*.rs"))
    if not rs_files:
        return False, f"No Rust source files under {src_dir}"

    stripped = "\n".join(
        _strip_rust_comments_and_strings(p.read_text(encoding="utf-8", errors="replace"))
        for p in rs_files
    )
    matched = [
        m for m in _M12_CONTRACT_MARKERS if re.search(rf"\b{re.escape(m)}\b", stripped)
    ]
    if not matched:
        return (
            False,
            "crates/prompt-engine/src/ is still the Milestone 0 stub "
            "(only `normalize_path` found; missing M1.2 contracts such as "
            "WildcardFilter, WorkshopBatchConfig, TaxonomyPreset, RecombineOptions, "
            "compute_reach, run_workshop_batch)",
        )
    return True, f"Found M1.2 prompt-engine contracts: {', '.join(matched)}"


def require_prompt_engine(reg: TargetRegistry) -> Path:
    """Verify Cargo toolchain and real M1.2 implementation of `crates/prompt-engine`."""
    pe_info = reg.require("prompt-engine")
    reg.require("cargo")
    assert pe_info.path is not None
    crate_dir = pe_info.path.parent
    ready, detail = _prompt_engine_has_m12_implementation(crate_dir)
    if not ready:
        raise TargetNotReadyError(
            f"[prompt-engine] status=awaiting_build: {detail}. "
            f"Hint: {pe_info.build_hint}"
        )
    return crate_dir


def _build_rust_probe_source() -> str:
    """Generate Rust probe binary source invoking `prompt_engine` M1.2 contracts."""
    return r'''
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use comfy_core::db::DbState;
use comfy_core::types::{ImageInfo, ImageMetadata};
use prompt_engine::pipeline::{run_workshop_batch, WorkshopBatchRequest};
use prompt_engine::recombine::benchmark::BuildOptions as BenchmarkBuildOptions;
use prompt_engine::recombine::export::ExportOptions;
use prompt_engine::recombine::ops::{
    recombine_benchmark_build, recombine_decompose, recombine_detect_injections,
    recombine_export_rules, recombine_lexicon_catalog, recombine_run,
    recombine_workflow_injections,
};
use prompt_engine::recombine::swap::RecombineOptions;
use prompt_engine::tagdict;
use prompt_engine::taxonomy::{classify_prompts, classify_registers, TaxonomyPreset};
use prompt_engine::traits::{DefaultMetadataSource, MetadataSource, NoopProgress};
use prompt_engine::workshop::expansion::expand_single_line;
use prompt_engine::workshop::ops::{
    compare_tags, filter_file_name, generate_wildcards, text_file_target,
};
use prompt_engine::workshop::reach::compute_reach;
use prompt_engine::workshop::utils::{
    is_prompt_syntax_token, remove_unbalanced_braces, split_prompt_tags,
};
use prompt_engine::workshop::WildcardFilter;
use serde_json::{json, Value};

struct TempProbeDir(PathBuf);
impl TempProbeDir {
    fn new(scratch_root: &Path, tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = scratch_root.join(format!(
            "pe_probe_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("create probe temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempProbeDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn prepare_app_data_with_dict(scratch_root: &Path, dict_csv: Option<&str>) -> Option<TempProbeDir> {
    tagdict::clear_cache();
    let csv = dict_csv?;
    let dir = TempProbeDir::new(scratch_root, "dict");
    let dict_file = tagdict::dict_path(dir.path());
    if let Some(parent) = dict_file.parent() {
        fs::create_dir_all(parent).expect("create tags dir");
    }
    fs::write(&dict_file, csv).expect("write danbooru.csv");
    Some(dir)
}

fn seed_db_from_paths(db_dir: &Path, paths: &[String]) -> DbState {
    let db = DbState::open(db_dir).expect("open probe DbState");
    let src = DefaultMetadataSource::default();
    let mut batch: Vec<(ImageInfo, ImageMetadata)> = Vec::new();
    for raw_path in paths {
        let p = Path::new(raw_path);
        if !p.is_file() {
            continue;
        }
        let meta: ImageMetadata = src
            .read_metadata(p)
            .unwrap_or_default()
            .into();
        let fs_meta = fs::metadata(p).ok();
        let mtime = fs_meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let size = fs_meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let info = ImageInfo {
            path: prompt_engine::normalize_path(raw_path),
            name,
            mtime,
            size,
        };
        batch.push((info, meta));
    }
    if !batch.is_empty() {
        db.write(|conn| {
            let refs: Vec<(&ImageInfo, ImageMetadata)> =
                batch.iter().map(|(i, m)| (i, m.clone())).collect();
            conn.insert_images_batch(refs).map_err(|e| e.to_string())
        })
        .expect("seed DbState");
    }
    db
}

fn collect_folder_images(folder: &str, recursive: bool) -> Vec<String> {
    let root = Path::new(folder);
    if !root.is_dir() {
        return Vec::new();
    }
    let mut walk = walkdir::WalkDir::new(root);
    if !recursive {
        walk = walk.max_depth(1);
    }
    walk.into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            let s = e.path().to_string_lossy();
            !s.contains("_Trash") && !s.contains("_Keep")
        })
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp"
                    )
                })
        })
        .map(|e| e.path().to_string_lossy().into_owned())
        .collect()
}

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let req: Value = serde_json::from_str(&input).expect("parse request JSON");
    let op = req["op"].as_str().unwrap_or("");
    let payload = &req["payload"];
    let scratch_root: PathBuf = req["scratch_root"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);

    let result = match op {
        "workshop_filter" => {
            let filter: WildcardFilter =
                serde_json::from_value(payload["filter"].clone()).expect("WildcardFilter");
            let prompts: Vec<String> =
                serde_json::from_value(payload["prompts"].clone()).expect("prompts");
            let threshold = payload["threshold"].as_f64().unwrap_or(0.5) as f32;
            let app_dir =
                prepare_app_data_with_dict(&scratch_root, payload["tag_dict_csv"].as_str());
            let lines = generate_wildcards(
                None,
                &DefaultMetadataSource::default(),
                app_dir.as_ref().map(|d| d.path()),
                &[],
                &prompts,
                threshold,
                &filter,
                &NoopProgress,
            )
            .expect("generate_wildcards");
            json!({ "lines": lines })
        }
        "merge_expand" => {
            let filter: WildcardFilter =
                serde_json::from_value(payload["filter"].clone()).expect("WildcardFilter");
            let lines: Vec<String> =
                serde_json::from_value(payload["lines"].clone()).expect("lines");
            let threshold = payload["threshold"].as_f64().unwrap_or(0.5) as f32;
            let merged = generate_wildcards(
                None,
                &DefaultMetadataSource::default(),
                None,
                &[],
                &lines,
                threshold,
                &filter,
                &NoopProgress,
            )
            .expect("generate_wildcards");
            let expanded: Vec<Vec<String>> =
                merged.iter().map(|l| expand_single_line(l)).collect();
            json!({ "merged": merged, "expanded": expanded })
        }
        "compare_tags" => {
            let filter: WildcardFilter =
                serde_json::from_value(payload["filter"].clone()).expect("WildcardFilter");
            let targets: Vec<String> =
                serde_json::from_value(payload["target_prompts"].clone()).unwrap_or_default();
            let paths: Vec<String> =
                serde_json::from_value(payload["paths"].clone()).unwrap_or_default();
            let compare_to: Vec<String> =
                serde_json::from_value(payload["comparison_prompts"].clone())
                    .unwrap_or_default();
            let threshold = payload["threshold"].as_f64().unwrap_or(0.5) as f32;
            let db_dir = if !paths.is_empty() {
                Some(TempProbeDir::new(&scratch_root, "cmp_db"))
            } else {
                None
            };
            let db = db_dir.as_ref().map(|d| seed_db_from_paths(d.path(), &paths));
            let out = compare_tags(
                db.as_ref(),
                &DefaultMetadataSource::default(),
                None,
                &paths,
                &targets,
                &[],
                &compare_to,
                threshold,
                &filter,
                &NoopProgress,
            )
            .expect("compare_tags");
            json!({ "lines": out })
        }
        "workshop_batch" => {
            let cfg: WorkshopBatchRequest = serde_json::from_value(payload["config"].clone())
                .expect("WorkshopBatchRequest");
            let db_dir = TempProbeDir::new(&scratch_root, "batch_db");
            let img_paths = if cfg.prompts.is_none() {
                collect_folder_images(&cfg.source_folder, cfg.recursive)
            } else {
                Vec::new()
            };
            let db = seed_db_from_paths(db_dir.path(), &img_paths);
            match run_workshop_batch(
                Some(&db),
                &DefaultMetadataSource::default(),
                None,
                &cfg,
                &NoopProgress,
            ) {
                Ok(res) => serde_json::to_value(res).expect("serialize batch result"),
                Err(err) => json!({ "error": err }),
            }
        }
        "compute_reach" => {
            let tags: Vec<String> =
                serde_json::from_value(payload["tags"].clone()).expect("tags");
            let reach = compute_reach(&tags);
            json!({ "reach": reach })
        }
        "utils_tokens" => {
            let prompt = payload["prompt"].as_str().unwrap_or("");
            let brace_input = payload["brace_input"].as_str().unwrap_or("");
            let tags = split_prompt_tags(prompt);
            let syntax_flags: Vec<bool> =
                tags.iter().map(|t| is_prompt_syntax_token(t)).collect();
            let balanced = remove_unbalanced_braces(brace_input);
            json!({
                "tags": tags,
                "syntax_flags": syntax_flags,
                "balanced": balanced,
            })
        }
        "path_guard" => {
            let filter_name = payload["filter_name"].as_str().unwrap_or("");
            let export_path = payload["export_path"].as_str().unwrap_or("");
            let filter_res = filter_file_name(filter_name);
            let export_res = text_file_target(Path::new(export_path));
            json!({
                "filter_ok": filter_res.is_ok(),
                "filter_err": filter_res.err(),
                "export_ok": export_res.is_ok(),
                "export_err": export_res.err(),
            })
        }
        "taxonomy_classify" => {
            let cfg: TaxonomyPreset =
                serde_json::from_value(payload["config"].clone()).expect("TaxonomyPreset");
            let lines: Vec<String> =
                serde_json::from_value(payload["lines"].clone()).expect("lines");
            let classified = classify_prompts(&lines, &cfg.subsets, &cfg.word_groups);
            let register_ids = classify_registers(&lines, &cfg.registers);
            json!({
                "classified": classified,
                "register_ids": register_ids,
            })
        }
        "recombine_catalog_decompose" => {
            let prompts: Vec<String> =
                serde_json::from_value(payload["prompts"].clone()).expect("prompts");
            let app_dir =
                prepare_app_data_with_dict(&scratch_root, payload["tag_dict_csv"].as_str())
                    .unwrap_or_else(|| TempProbeDir::new(&scratch_root, "empty_app"));
            let catalog = recombine_lexicon_catalog(app_dir.path());
            let decomposed = recombine_decompose(app_dir.path(), prompts);
            json!({
                "catalog": catalog,
                "decomposed": decomposed,
            })
        }
        "recombine_run" => {
            let lines: Vec<String> =
                serde_json::from_value(payload["corpus_lines"].clone()).expect("corpus_lines");
            let opts: RecombineOptions =
                serde_json::from_value(payload["options"].clone()).expect("RecombineOptions");
            let app_dir =
                prepare_app_data_with_dict(&scratch_root, payload["tag_dict_csv"].as_str())
                    .unwrap_or_else(|| TempProbeDir::new(&scratch_root, "empty_app"));
            let res = recombine_run(app_dir.path(), lines, opts);
            let prompt_texts: Vec<String> =
                res.prompts.iter().map(|p| p.text.clone()).collect();
            json!({
                "prompts": prompt_texts,
                "details": res.prompts,
                "stats": res.stats,
            })
        }
        "recombine_injections" => {
            let folder = payload["folder"].as_str().unwrap_or("");
            let recursive = payload["recursive"].as_bool().unwrap_or(false);
            let sample = payload["sample"].as_u64().unwrap_or(24) as usize;
            let corpus_lines: Vec<String> =
                serde_json::from_value(payload["corpus_lines"].clone()).unwrap_or_default();
            let min_share = payload["min_share"].as_f64().unwrap_or(0.85) as f32;
            let app_dir =
                prepare_app_data_with_dict(&scratch_root, payload["tag_dict_csv"].as_str())
                    .unwrap_or_else(|| TempProbeDir::new(&scratch_root, "empty_app"));
            let workflow = recombine_workflow_injections(folder, recursive, sample);
            let candidates = recombine_detect_injections(app_dir.path(), corpus_lines, min_share);
            json!({
                "workflow": workflow,
                "candidates": candidates,
            })
        }
        "recombine_export_rules" => {
            let opts: ExportOptions =
                serde_json::from_value(payload["options"].clone()).expect("ExportOptions");
            let app_dir =
                prepare_app_data_with_dict(&scratch_root, payload["tag_dict_csv"].as_str())
                    .unwrap_or_else(|| TempProbeDir::new(&scratch_root, "empty_app"));
            let res = recombine_export_rules(app_dir.path(), opts);
            serde_json::to_value(res).expect("serialize export result")
        }
        "recombine_benchmark" => {
            let wildcard_dir = payload["wildcard_dir"].as_str().unwrap_or("").to_string();
            let expression = payload["expression"].as_str().unwrap_or("").to_string();
            let app_dir = TempProbeDir::new(&scratch_root, "bench_app");
            let mut opts = BenchmarkBuildOptions::default();
            opts.wildcard_dir = wildcard_dir;
            opts.expression = expression;
            match recombine_benchmark_build(app_dir.path(), opts) {
                Ok(res) => json!({ "ok": true, "result": res }),
                Err(err) => json!({ "ok": false, "error": err }),
            }
        }
        other => panic!("Unknown probe op: {other}"),
    };

    println!("{}", serde_json::to_string(&result).expect("serialize output"));
}
'''


_COMPILED_PROBE_EXE: dict[tuple[str, str], Path] = {}


def run_prompt_engine_probe(
    ws: TempWorkspace,
    reg: TargetRegistry,
    op: str,
    payload: dict[str, Any],
    *,
    timeout: float = 300.0,
) -> dict[str, Any]:
    """Compile and execute a real Rust probe binary linking `crates/prompt-engine`."""
    crate_dir = require_prompt_engine(reg)
    cargo_info = reg.require("cargo")
    assert cargo_info.path is not None

    scratch_root = ws.temp_dir / "pe_scratch"
    scratch_root.mkdir(parents=True, exist_ok=True)

    crate_posix = crate_dir.resolve().as_posix()
    comfy_core_posix = (reg.repo_root / "crates" / "comfy-core").resolve().as_posix()
    cargo_toml = (
        '[package]\n'
        'name = "comfyview-e2e-prompt-probe"\n'
        'version = "0.1.0"\n'
        'edition = "2021"\n\n'
        '[dependencies]\n'
        f'comfy-core = {{ path = "{comfy_core_posix}" }}\n'
        f'prompt-engine = {{ path = "{crate_posix}" }}\n'
        'serde = { version = "1", features = ["derive"] }\n'
        'serde_json = "1"\n'
        'walkdir = "2"\n'
    )
    probe_source = _build_rust_probe_source()

    override_target = os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip()
    e2e_target_dir = (
        Path(override_target).resolve()
        if override_target
        else (reg.repo_root / "target_test_e2e").resolve()
    )
    build_env = ws.cargo_env({"CARGO_TARGET_DIR": str(e2e_target_dir)})
    run_env = ws.env({"CARGO_TARGET_DIR": str(e2e_target_dir)})

    exe_name = "comfyview-e2e-prompt-probe.exe" if os.name == "nt" else "comfyview-e2e-prompt-probe"
    exe_path = e2e_target_dir / "debug" / exe_name
    cache_key = (
        str(e2e_target_dir),
        hashlib.sha256((cargo_toml + "\n" + probe_source).encode("utf-8")).hexdigest(),
    )

    if cache_key not in _COMPILED_PROBE_EXE or not exe_path.is_file():
        probe_dir = ws.temp_dir / "pe_probe"
        src_dir = probe_dir / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        (probe_dir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")
        (src_dir / "main.rs").write_text(probe_source, encoding="utf-8")

        # Seed Cargo.lock from repo root when present so --offline can resolve workspace deps cleanly.
        repo_lock = reg.repo_root / "Cargo.lock"
        probe_lock = probe_dir / "Cargo.lock"
        if repo_lock.is_file() and not probe_lock.exists():
            probe_lock.write_text(repo_lock.read_text(encoding="utf-8"), encoding="utf-8")

        build_proc = ws.spawn(
            [str(cargo_info.path), "build", "--quiet", "--offline"],
            cwd=probe_dir,
            env=build_env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        b_out, b_err = build_proc.communicate(timeout=timeout)
        if build_proc.returncode != 0:
            # Retry once without --offline in case Cargo needs local index lookup
            build_proc2 = ws.spawn(
                [str(cargo_info.path), "build", "--quiet"],
                cwd=probe_dir,
                env=build_env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            b_out, b_err = build_proc2.communicate(timeout=timeout)
            if build_proc2.returncode != 0:
                raise AssertionError(
                    f"Rust prompt-engine probe build failed for op={op!r} (rc={build_proc2.returncode}):\n"
                    f"STDOUT:\n{b_out}\nSTDERR:\n{b_err}"
                )
        if not exe_path.is_file():
            raise AssertionError(f"Rust prompt-engine probe binary missing after build: {exe_path}")
        _COMPILED_PROBE_EXE[cache_key] = exe_path

    req_json = json.dumps(
        {"op": op, "payload": payload, "scratch_root": str(scratch_root)},
        ensure_ascii=False,
    )
    proc = ws.spawn(
        [str(_COMPILED_PROBE_EXE[cache_key])],
        cwd=ws.temp_dir,
        env=run_env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    stdout, stderr = proc.communicate(input=req_json, timeout=timeout)
    if proc.returncode != 0:
        raise AssertionError(
            f"Rust prompt-engine probe failed for op={op!r} (rc={proc.returncode}):\n"
            f"STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        )

    last_line = next((ln for ln in reversed(stdout.splitlines()) if ln.strip()), "")
    if not last_line:
        raise AssertionError(f"Empty stdout from prompt-engine probe op={op!r}; stderr={stderr}")
    return json.loads(last_line)


def run_vitest_probe(
    ws: TempWorkspace,
    reg: TargetRegistry,
    test_filename: str,
    tsx_code: str,
    *,
    timeout: float = 120.0,
) -> dict[str, Any]:
    """Execute a real Vitest/jsdom test file inside `ws.temp_dir` against `<repo>/src`."""
    vitest_info = reg.require("vitest")
    npx_info = reg.require("npx")
    assert vitest_info.path is not None

    probe_dir = ws.temp_dir / "vitest_probe"
    probe_dir.mkdir(parents=True, exist_ok=True)
    repo_posix = reg.repo_root.resolve().as_posix()
    probe_posix = probe_dir.resolve().as_posix()
    report_path = probe_dir / "vitest_report.json"

    config_src = f"""
import {{ createRequire }} from 'node:module';
const req = createRequire('{repo_posix}/package.json');
const reactMod = await import('file:///' + req.resolve('@vitejs/plugin-react').replace(/\\\\/g, '/'));
const react = reactMod.default ?? reactMod;

export default {{
  root: '{repo_posix}',
  plugins: [react()],
  resolve: {{
    alias: {{
      '@testing-library/react': '{repo_posix}/node_modules/@testing-library/react',
      '@testing-library/jest-dom': '{repo_posix}/node_modules/@testing-library/jest-dom',
      '@testing-library/user-event': '{repo_posix}/node_modules/@testing-library/user-event',
      'react': '{repo_posix}/node_modules/react',
      'react-dom': '{repo_posix}/node_modules/react-dom',
      'vitest': '{repo_posix}/node_modules/vitest',
      'lucide-react': '{repo_posix}/node_modules/lucide-react',
      'zustand': '{repo_posix}/node_modules/zustand',
      '@tauri-apps/api': '{repo_posix}/node_modules/@tauri-apps/api',
      '@tauri-apps/plugin-dialog': '{repo_posix}/node_modules/@tauri-apps/plugin-dialog',
      '@tauri-apps/plugin-fs': '{repo_posix}/node_modules/@tauri-apps/plugin-fs',
      '@tauri-apps/plugin-store': '{repo_posix}/node_modules/@tauri-apps/plugin-store',
      '@tauri-apps/plugin-opener': '{repo_posix}/node_modules/@tauri-apps/plugin-opener',
    }},
  }},
  test: {{
    globals: true,
    environment: 'jsdom',
    setupFiles: ['{repo_posix}/src/test/setup.ts'],
    include: ['{probe_posix}/**/*.test.{{ts,tsx}}'],
  }},
}};
""".lstrip()

    config_path = probe_dir / "vitest.config.mjs"
    test_path = probe_dir / test_filename
    config_path.write_text(config_src, encoding="utf-8")
    test_path.write_text(tsx_code, encoding="utf-8")

    if vitest_info.path.name.lower().startswith("npx"):
        assert npx_info.path is not None
        cmd = [
            str(npx_info.path),
            "--no-install",
            "vitest",
            "run",
            "--config",
            str(config_path),
            "--reporter=json",
            f"--outputFile={report_path}",
        ]
    else:
        cmd = [
            str(vitest_info.path),
            "run",
            "--config",
            str(config_path),
            "--reporter=json",
            f"--outputFile={report_path}",
        ]

    env = ws.env({"VITEST": "true"})
    proc = ws.spawn(
        cmd,
        cwd=reg.repo_root,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    stdout, stderr = proc.communicate(timeout=timeout)

    if not report_path.is_file():
        raise AssertionError(
            f"Vitest probe did not emit report JSON (rc={proc.returncode}):\n"
            f"STDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        )

    report = json.loads(report_path.read_text(encoding="utf-8"))
    failures: list[str] = []
    for suite in report.get("testResults", []):
        for assertion in suite.get("assertionResults", []):
            if assertion.get("status") != "passed":
                msgs = "\n".join(assertion.get("failureMessages", []))
                failures.append(f"{assertion.get('fullName', '?')}:\n{msgs}")

    if proc.returncode != 0 or report.get("numFailedTests", 0) > 0 or failures:
        raise AssertionError(
            f"Vitest probe failed (rc={proc.returncode}, "
            f"passed={report.get('numPassedTests')}, failed={report.get('numFailedTests')}):\n"
            + "\n---\n".join(failures)
            + (f"\nSTDERR:\n{stderr}" if stderr.strip() else "")
        )

    if report.get("numPassedTests", 0) < 1:
        raise AssertionError(f"Vitest probe ran 0 tests! stdout={stdout}\nstderr={stderr}")
    return report


def resolve_taxonomy_component(repo_root: Path) -> tuple[str, str]:
    """Resolve `TagTaxonomy` (post-rebrand) or `TagClassifier` (pre-rebrand) cleanly."""
    candidates = [
        (repo_root / "src/components/TagTaxonomy.tsx", "TagTaxonomy"),
        (repo_root / "src/components/tagtaxonomy/TagTaxonomy.tsx", "TagTaxonomy"),
        (repo_root / "src/components/TagClassifier.tsx", "TagClassifier"),
    ]
    for path, symbol in candidates:
        if path.is_file():
            return path.resolve().as_posix(), symbol
    raise AssertionError("Neither TagTaxonomy.tsx nor TagClassifier.tsx exists under src/components/")


# ---------------------------------------------------------------------------
# Tier 1 FA5 Tests: Wildcard Workshop & Batch Mode (5 happy-path tests)
# ---------------------------------------------------------------------------

SAMPLE_TAG_DICT_CSV = "\n".join(
    [
        "1girl,0,6008644,",
        "solo,0,5000954,",
        "blonde hair,0,1200000,",
        "black hair,0,1100000,",
        "blue eyes,0,980000,",
        "aris (blue archive),4,15000,",
        "masterpiece,0,3000000,",
        "best quality,0,2800000,",
        "obscure_rare_tag,0,5,",
        "starry sky,0,45000,",
        "lantern,0,32000,",
    ]
)


@e2e_test(tier=1, area="FA5")
class TestFA5WorkshopAndBatchTier1(unittest.TestCase):
    """Happy-path E2E tests for Wildcard Workshop & Batch Mode (FA5)."""

    def test_01_workshop_filter_exceptions_ssot_and_simple_mode(self) -> None:
        """Verify Workshop filter precedence, Exceptions SSOT, max_words, and simple_mode."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t1_01_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            tsx = f"""
import {{ describe, it, expect }} from 'vitest';
import {{ tagExclusionReason, isTagExcluded }} from '{repo_posix}/src/components/wildcardtools/filterState';

const makeFilter = (over: Record<string, unknown> = {{}}) => ({{
  partial_match: [],
  exact_match: [],
  exceptions: [],
  max_words: 0,
  min_tags: 0,
  max_depth: 0,
  simple_mode: false,
  simple_exclusions: [],
  mix_mode: false,
  mix_depth: 0,
  mix_tandem_min_branches: 0,
  mix_tandem_ratio: 0,
  preserve_order: false,
  use_enhanced: false,
  drop_categories: [],
  identity_groups: [],
  abstract_facets: [],
  min_post_count: 0,
  result_order: 'source',
  order_seed: 1,
  ...over,
}}) as any;

describe('FA5 Workshop filter SSOT', () => {{
  it('enforces exceptions > exact > partial > max_words and simple_mode isolation', () => {{
    const filter = makeFilter({{
      exact_match: ['masterpiece', 'best quality'],
      partial_match: ['watermark'],
      exceptions: ['best quality', 'artist watermark'],
      max_words: 2,
    }});
    expect(tagExclusionReason('masterpiece', filter)).toBe('exact');
    expect(isTagExcluded('masterpiece', filter)).toBe(true);
    expect(tagExclusionReason('best quality', filter)).toBe('exception');
    expect(isTagExcluded('best quality', filter)).toBe(false);
    expect(tagExclusionReason('text watermark', filter)).toBe('partial');
    expect(tagExclusionReason('artist watermark', filter)).toBe('exception');
    expect(tagExclusionReason('very long descriptive phrase', filter)).toBe('max-words');
    expect(tagExclusionReason('starry sky', filter)).toBe(null);

    const simple = makeFilter({{
      simple_mode: true,
      simple_exclusions: ['QUALITY'],
      exact_match: ['solo'],
    }});
    expect(tagExclusionReason('Best Quality', simple)).toBe('simple');
    expect(tagExclusionReason('solo', simple)).toBe(null);
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa5_filter_ssot.test.ts", tsx)

            # Now exercise real Rust prompt-engine WildcardFilter SSOT
            payload = {
                "prompts": [
                    "1girl, masterpiece, best quality, text watermark, artist watermark, very long descriptive phrase, starry sky"
                ],
                "filter": {
                    "partial_match": ["watermark"],
                    "exact_match": list(WORKSHOP_RULES["removeTags"]),
                    "exceptions": list(WORKSHOP_RULES["exemptTags"]) + ["artist watermark"],
                    "max_words": 2,
                    "min_tags": 1,
                    "max_depth": 4,
                    "simple_mode": False,
                    "simple_exclusions": ["QUALITY"],
                    "mix_mode": False,
                    "mix_depth": 0,
                    "mix_tandem_min_branches": 2,
                    "mix_tandem_ratio": 0.5,
                    "preserve_order": True,
                    "use_enhanced": False,
                    "drop_categories": [],
                    "identity_groups": [],
                    "abstract_facets": [],
                    "min_post_count": 0,
                },
                "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
            }
            res = run_prompt_engine_probe(ws, reg, "workshop_filter", payload)
            lines = res.get("lines", [])
            self.assertEqual(len(lines), 1)
            tags = [t.strip() for t in lines[0].split(",") if t.strip()]
            self.assertIn("best quality", tags)
            self.assertIn("artist watermark", tags)
            self.assertIn("starry sky", tags)
            self.assertNotIn("masterpiece", tags)
            self.assertNotIn("text watermark", tags)
            self.assertNotIn("very long descriptive phrase", tags)

            # Simple mode ignores exact_match/max_words and applies simple_exclusions case-insensitively
            payload["filter"]["simple_mode"] = True
            res_simple = run_prompt_engine_probe(ws, reg, "workshop_filter", payload)
            simple_tags = [t.strip() for t in res_simple["lines"][0].split(",") if t.strip()]
            self.assertIn("masterpiece", simple_tags)
            self.assertNotIn("best quality", simple_tags)

    def test_02_regexset_tag_rules_min_posts_drop_kind_and_vary(self) -> None:
        """Verify drop_categories, identity_groups, min_post_count, and Vary (abstract_facets)."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t1_02_") as ws:
            payload = {
                "prompts": [
                    "1girl, blonde hair, blue eyes, aris (blue archive), obscure_rare_tag, starry sky, masterpiece",
                    "1girl, black hair, blue eyes, aris (blue archive), starry sky, masterpiece",
                ],
                "filter": {
                    "partial_match": [],
                    "exact_match": [],
                    "exceptions": [],
                    "max_words": 0,
                    "min_tags": 1,
                    "max_depth": 4,
                    "simple_mode": False,
                    "simple_exclusions": [],
                    "mix_mode": False,
                    "mix_depth": 0,
                    "mix_tandem_min_branches": 2,
                    "mix_tandem_ratio": 0.5,
                    "preserve_order": False,
                    "use_enhanced": False,
                    "drop_categories": ["character", "quality"],
                    "identity_groups": ["hair", "eyes"],
                    "abstract_facets": ["color:hair"],
                    "min_post_count": 1000,
                },
                "tag_dict_csv": SAMPLE_TAG_DICT_CSV,
            }
            res = run_prompt_engine_probe(ws, reg, "workshop_filter", payload)
            joined = "\n".join(res.get("lines", []))
            self.assertNotIn("aris (blue archive)", joined)
            self.assertNotIn("masterpiece", joined)
            self.assertNotIn("blue eyes", joined)
            self.assertNotIn("obscure_rare_tag", joined)
            self.assertIn("starry sky", joined)
            # Abstract facet outranks identity_groups: hair values are varied, not dropped
            self.assertTrue(
                "{black hair|blonde hair}" in joined or "{blonde hair|black hair}" in joined,
                f"Expected abstracted hair facet in output, got: {joined!r}",
            )

    def test_03_cleaning_base_card_compare_tags_preserve_order(self) -> None:
        """Verify compare_tags honors preserve_order=True and use_enhanced metadata."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t1_03_") as ws:
            p1 = ws.library_dir / "img_01.png"
            p2 = ws.library_dir / "img_02.png"
            p3 = ws.library_dir / "img_03_enhanced.png"
            p1.write_bytes(make_a1111_png(positive="1girl, smile, blue dress, outdoors"))
            p2.write_bytes(make_a1111_png(positive="1girl, outdoors, smile, red dress"))
            p3.write_bytes(
                make_a1111_png(
                    positive="1girl, simple input",
                    enhanced_prompt="1girl, enhanced moonlight, lantern, outdoors",
                )
            )

            base_filter = {
                "partial_match": [],
                "exact_match": [],
                "exceptions": [],
                "max_words": 0,
                "min_tags": 1,
                "max_depth": 4,
                "simple_mode": False,
                "simple_exclusions": [],
                "mix_mode": False,
                "mix_depth": 0,
                "mix_tandem_min_branches": 2,
                "mix_tandem_ratio": 0.5,
                "preserve_order": True,
                "use_enhanced": False,
                "drop_categories": [],
                "identity_groups": [],
                "abstract_facets": [],
                "min_post_count": 0,
            }

            res = run_prompt_engine_probe(
                ws,
                reg,
                "compare_tags",
                {
                    "paths": [],
                    "target_prompts": [
                        "1girl, smile, blue dress, outdoors",
                        "1girl, outdoors, smile, red dress",
                    ],
                    "comparison_prompts": ["outdoors"],
                    "filter": base_filter,
                },
            )
            lines = res.get("lines", [])
            self.assertEqual(len(lines), 2)
            # With preserve_order=True, original per-line tag order stays distinct
            self.assertEqual(lines[0], "1girl, smile, blue dress")
            self.assertEqual(lines[1], "1girl, smile, red dress")

            # use_enhanced=True extracts enhanced_prompt and skips non-enhanced images
            enh_filter = dict(base_filter, use_enhanced=True)
            res_enh = run_prompt_engine_probe(
                ws,
                reg,
                "compare_tags",
                {
                    "paths": [str(p1), str(p2), str(p3)],
                    "target_prompts": [],
                    "comparison_prompts": ["outdoors"],
                    "filter": enh_filter,
                },
            )
            enh_lines = res_enh.get("lines", [])
            self.assertEqual(enh_lines, ["1girl, enhanced moonlight, lantern"])

    def test_04_compute_reach_and_workshop_batch_mode(self) -> None:
        """Verify computeReach + Workshop Batch SFW/NSFW split, register mode, datePrefix, dedupe."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t1_04_") as ws:
            repo_posix = reg.repo_root.resolve().as_posix()
            # 1) Vitest check of TS computeReach + orderResults
            tsx = f"""
import {{ describe, it, expect }} from 'vitest';
import {{ computeReach, filterAndSortTags }} from '{repo_posix}/src/components/ui/tagReach';
import {{ orderResults }} from '{repo_posix}/src/components/wildcardtools/resultOrder';

describe('FA5 computeReach and orderResults', () => {{
  it('computes exact substring reach across repeated bigrams, 1-char, and Unicode tags', () => {{
    const tags = ['a', 'aa', 'aaaa', 'hair', 'long hair', 'blue hair', '눈', '푸른 눈'];
    const reach = computeReach(tags);
    expect(reach.get('a')).toBe(6);
    expect(reach.get('aa')).toBe(2);
    expect(reach.get('aaaa')).toBe(1);
    expect(reach.get('hair')).toBe(3);
    expect(reach.get('long hair')).toBe(1);
    expect(reach.get('눈')).toBe(2);
    expect(reach.get('푸른 눈')).toBe(1);

    const sorted = filterAndSortTags([...tags].sort(), '', 'reach', reach);
    expect(sorted[0]).toBe('a');
  }});

  it('produces deterministic seeded permutations in orderResults', () => {{
    const lines = ['1girl, blue dress, park', '1girl, red dress, park', '1boy, suit, cafe', 'landscape, snow'];
    const r1 = orderResults(lines, 'random', 42);
    const r2 = orderResults(lines, 'random', 42);
    expect(r1).toEqual(r2);
    expect([...r1].sort()).toEqual([...lines].sort());
    expect([...orderResults(lines, 'similarity', 42)].sort()).toEqual([...lines].sort());
  }});
}});
"""
            run_vitest_probe(ws, reg, "fa5_reach_order.test.ts", tsx)

            # 2) Generate mixed SFW + NSFW synthetic PNGs in ws.library_dir
            for idx, prompt in enumerate(SFW_PROMPTS[:3]):
                (ws.library_dir / f"sfw_{idx}.png").write_bytes(make_comfy_png(positive=prompt))
            # Duplicate SFW prompt to verify removeDuplicates
            (ws.library_dir / "sfw_dup.png").write_bytes(make_comfy_png(positive=SFW_PROMPTS[0]))
            for idx, prompt in enumerate(NSFW_PROMPTS[:2]):
                (ws.library_dir / f"nsfw_{idx}.png").write_bytes(make_a1111_png(positive=prompt))

            # 3) Rust compute_reach parity
            reach_res = run_prompt_engine_probe(
                ws,
                reg,
                "compute_reach",
                {"tags": ["a", "aa", "aaaa", "hair", "long hair", "blue hair", "눈", "푸른 눈"]},
            )
            self.assertEqual(reach_res["reach"]["hair"], 3)
            self.assertEqual(reach_res["reach"]["눈"], 2)

            # 4) Workshop Batch Mode: SFW/NSFW split + datePrefix + saveRaw + removeDuplicates
            split_out = ws.output_dir / "split_out"
            split_out.mkdir(parents=True, exist_ok=True)
            batch_res = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_batch",
                {
                    "config": {
                        "sourceFolder": str(ws.library_dir),
                        "outputFolder": str(split_out),
                        "recursive": False,
                        "separationMode": "split",
                        "nsfwTags": ["nsfw", "nude", "explicit"],
                        "saveRaw": True,
                        "removeDuplicates": True,
                        "datePrefix": True,
                        "preset": {
                            "subsets": [
                                {"id": 1, "name": "Subject", "keywords": ["1girl", "1boy"], "excludeKeywords": []},
                            ],
                            "wordGroups": [],
                            "registers": [],
                        },
                    }
                },
            )
            self.assertNotIn("error", batch_res)
            saved_files = [Path(p) for p in batch_res.get("savedFiles", [])]
            self.assertTrue(len(saved_files) >= 3, f"Expected SFW/NSFW/raw files, got {saved_files}")
            for fp in saved_files:
                self.assertTrue(fp.is_file(), f"Missing batch output file {fp}")
                # YYMMDD_ prefix
                self.assertRegex(fp.name, r"^\d{6}_")
            self.assertTrue(any("sfw" in fp.name.lower() for fp in saved_files))
            self.assertTrue(any("nsfw" in fp.name.lower() for fp in saved_files))
            self.assertTrue(any("raw" in fp.name.lower() for fp in saved_files))
            self.assertLess(batch_res["cleanedLines"], batch_res["totalLines"])

            # 5) Register partitioning overrides SFW/NSFW split
            reg_out = ws.output_dir / "reg_out"
            reg_out.mkdir(parents=True, exist_ok=True)
            reg_res = run_prompt_engine_probe(
                ws,
                reg,
                "workshop_batch",
                {
                    "config": {
                        "sourceFolder": str(ws.library_dir),
                        "outputFolder": str(reg_out),
                        "recursive": False,
                        "separationMode": "split",
                        "nsfwTags": ["nsfw", "nude", "explicit"],
                        "saveRaw": False,
                        "removeDuplicates": True,
                        "datePrefix": False,
                        "preset": {
                            "subsets": [
                                {"id": 1, "name": "Subject", "keywords": ["1girl", "1boy"], "excludeKeywords": []},
                            ],
                            "wordGroups": [],
                            "registers": [
                                {"id": 1, "name": "explicit", "keywords": ["explicit", "nude"], "excludeKeywords": []},
                                {"id": 2, "name": "daily", "keywords": [], "excludeKeywords": [], "isFallback": True},
                            ],
                        },
                    }
                },
            )
            reg_files = [Path(p).name for p in reg_res.get("savedFiles", [])]
            self.assertTrue(any("explicit" in n for n in reg_files), f"Expected explicit register file in {reg_files}")
            self.assertTrue(any("daily" in n for n in reg_files), f"Expected daily fallback file in {reg_files}")

    def test_05_wildcard_expansion_merge_mix_and_export(self) -> None:
        """Verify merge_tag_groups determinism, mix_mode, expand_single_line, and file export."""
        reg = TargetRegistry()
        with TempWorkspace(prefix="fa5_t1_05_") as ws:
            lines = [
                "1girl, silver hair, blue dress, starry sky, lantern",
                "1girl, blonde hair, red dress, starry sky, lantern",
                "1girl, black hair, green dress, starry sky, lantern",
            ]
            flt = {
                "partial_match": [],
                "exact_match": [],
                "exceptions": [],
                "max_words": 0,
                "min_tags": 1,
                "max_depth": 4,
                "simple_mode": False,
                "simple_exclusions": [],
                "mix_mode": False,
                "mix_depth": 0,
                "mix_tandem_min_branches": 2,
                "mix_tandem_ratio": 0.5,
                "preserve_order": False,
                "use_enhanced": False,
                "drop_categories": [],
                "identity_groups": [],
                "abstract_facets": [],
                "min_post_count": 0,
            }
            r1 = run_prompt_engine_probe(ws, reg, "merge_expand", {"lines": lines, "threshold": 0.4, "filter": flt})
            r2 = run_prompt_engine_probe(ws, reg, "merge_expand", {"lines": lines, "threshold": 0.4, "filter": flt})
            self.assertEqual(r1["merged"], r2["merged"])
            self.assertTrue(len(r1["merged"]) >= 1)
            for m in r1["merged"]:
                self.assertNotIn("{,}", m)
                self.assertEqual(m.count("{"), m.count("}"))
                self.assertTrue(m.strip())

            # Expanded lines must recover every original prompt's tag set
            flat_expanded = {frozenset(t.strip() for t in item.split(",") if t.strip()) for grp in r1["expanded"] for item in grp}
            for orig in lines:
                orig_set = frozenset(t.strip() for t in orig.split(",") if t.strip())
                self.assertIn(orig_set, flat_expanded)

            # Mix mode expands cross-branch combinations cleanly
            mix_flt = dict(flt, mix_mode=True, mix_depth=0, mix_tandem_min_branches=2, mix_tandem_ratio=0.5)
            r_mix = run_prompt_engine_probe(ws, reg, "merge_expand", {"lines": lines, "threshold": 0.4, "filter": mix_flt})
            self.assertTrue(len(r_mix["merged"]) >= 1)
            self.assertTrue(len(r_mix["expanded"][0]) >= 3)

            # Export target validation succeeds for valid .txt inside output_dir
            out_txt = ws.output_dir / "wildcards_export.txt"
            guard = run_prompt_engine_probe(
                ws,
                reg,
                "path_guard",
                {"filter_name": "custom_rules.txt", "export_path": str(out_txt)},
            )
            self.assertTrue(guard["filter_ok"])
            self.assertTrue(guard["export_ok"])
            out_txt.write_text("\n".join(r_mix["merged"]), encoding="utf-8")
            self.assertTrue(out_txt.is_file())
            self.assertGreater(out_txt.stat().st_size, 0)
