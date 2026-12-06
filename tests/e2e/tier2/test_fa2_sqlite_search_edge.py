"""Tier 2 E2E edge/boundary/negative tests for FA2: SQLite v3 Database & Search."""

from __future__ import annotations

import concurrent.futures
import json
import os
import shutil
import sqlite3
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import generate_corpus_10k, make_a1111_png, make_png
from tests.e2e.fixtures.sample_prompts import UNICODE_PROMPTS
from tests.e2e.lib.oracles import SqliteV3Oracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, e2e_test


def _cargo_env(ws: TempWorkspace, extra: dict[str, str] | None = None) -> dict[str, str]:
    return ws.cargo_env(extra)


def _run_comfy_probe(
    ws: TempWorkspace,
    cargo_path: Path,
    main_rs: str,
    *,
    timeout: float = 120.0,
) -> dict[str, object]:
    """Compile & run an ephemeral Rust probe linking `crates/comfy-core`."""
    probe_dir = ws.temp_dir / f"comfy_probe_{time.monotonic_ns()}"
    src_dir = probe_dir / "src"
    src_dir.mkdir(parents=True, exist_ok=True)
    comfy_core_dir = str((ws.repo_root / "crates" / "comfy-core").resolve()).replace("\\", "/")
    (probe_dir / "Cargo.toml").write_text(
        (
            '[package]\nname = "e2e_fa2_edge_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
            '[dependencies]\n'
            f'comfy-core = {{ path = "{comfy_core_dir}" }}\n'
            'serde_json = "1"\n'
        ),
        encoding="utf-8",
    )
    lock_src = ws.repo_root / "Cargo.lock"
    if lock_src.is_file():
        shutil.copy2(lock_src, probe_dir / "Cargo.lock")
    (src_dir / "main.rs").write_text(main_rs, encoding="utf-8")

    proc = subprocess.run(
        [
            str(cargo_path),
            "run",
            "--manifest-path",
            str(probe_dir / "Cargo.toml"),
            "--offline",
        ],
        cwd=str(ws.repo_root),
        env=_cargo_env(ws),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"comfy-core probe failed (exit={proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )
    lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        return {}
    return json.loads(lines[-1])


def _assert_comfy_v3_schema(testcase: unittest.TestCase, oracle: SqliteV3Oracle) -> None:
    """Enforce exact `crates/comfy-core/src/db.rs` v3 schema (WAL, 6 tables, NOCASE indexes)."""
    mode_row = oracle.conn.execute("PRAGMA journal_mode").fetchone()
    mode = str(mode_row[0]).lower() if mode_row else ""
    testcase.assertEqual(mode, "wal", f"Expected SQLite journal_mode='wal', got {mode!r}")

    tables = {
        str(r["name"]): str(r["sql"] or "")
        for r in oracle.conn.execute(
            "SELECT name, sql FROM sqlite_master WHERE type='table'"
        ).fetchall()
    }
    for req in ("images", "image_prompts", "image_raw", "image_tags", "tag_counts", "image_fts"):
        testcase.assertIn(req, tables, f"Missing required v3 table {req!r}; found {sorted(tables)}")
    testcase.assertIn("fts5", tables["image_fts"].lower())

    def cols(table: str) -> set[str]:
        return {str(r["name"]) for r in oracle.conn.execute(f"PRAGMA table_info({table})").fetchall()}

    img_cols = cols("images")
    for col in (
        "id",
        "path",
        "name",
        "folder",
        "mtime",
        "size",
        "width",
        "height",
        "batch_key",
        "model",
        "sampler",
        "steps",
        "cfg",
        "seed",
        "has_metadata",
        "has_enhanced",
        "is_nsfw",
        "prompt_summary",
        "negative_summary",
    ):
        testcase.assertIn(col, img_cols, f"images missing column {col!r}")
    testcase.assertNotIn("raw", img_cols)
    testcase.assertNotIn("prompt", img_cols)

    testcase.assertTrue({"image_id", "prompt", "negative_prompt", "enhanced_prompt"}.issubset(cols("image_prompts")))
    testcase.assertTrue({"image_id", "raw_metadata"}.issubset(cols("image_raw")))
    testcase.assertTrue({"image_id", "tag"}.issubset(cols("image_tags")))
    testcase.assertTrue({"tag", "count"}.issubset(cols("tag_counts")))

    nocase_indexed_cols: set[str] = set()
    for idx_row in oracle.conn.execute("PRAGMA index_list(images)").fetchall():
        if idx_row["partial"]:
            continue
        idx_name = str(idx_row["name"]).replace('"', '""')
        for col_row in oracle.conn.execute(f'PRAGMA index_xinfo("{idx_name}")').fetchall():
            col_name = col_row["name"]
            if (
                col_name is not None
                and int(col_row["key"]) == 1
                and int(col_row["seqno"]) == 0
                and str(col_row["coll"]).upper() == "NOCASE"
            ):
                nocase_indexed_cols.add(str(col_name).lower())

    testcase.assertIn("path", nocase_indexed_cols)
    testcase.assertIn("folder", nocase_indexed_cols)


def _spawn_gpui_wait_db(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    *,
    min_rows: int = 0,
    recursive: bool = False,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], Path]:
    if recursive:
        settings_path = ws.app_data_dir / "settings.json"
        settings: dict[str, object] = {}
        if settings_path.is_file():
            try:
                loaded = json.loads(settings_path.read_text(encoding="utf-8"))
                if isinstance(loaded, dict):
                    settings = loaded
            except Exception:
                settings = {}
        viewer = settings.get("viewer")
        if not isinstance(viewer, dict):
            viewer = {}
            settings["viewer"] = viewer
        viewer["recursive"] = True
        settings_path.write_text(json.dumps(settings), encoding="utf-8")

    stdout_log = ws.temp_dir / f"gpui_t2_fa2_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_t2_fa2_err_{time.monotonic_ns()}.log"
    out_f = stdout_log.open("wb")
    err_f = stderr_log.open("wb")
    try:
        proc = ws.spawn(
            [str(gpui_path), str(folder)],
            cwd=ws.repo_root,
            env=ws.env(),
            stdout=out_f,
            stderr=err_f,
        )
    finally:
        out_f.close()
        err_f.close()

    db_path = ws.app_data_dir / ".image_manager_v3.db"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        rc = proc.poll()
        if rc is not None and rc != 0:
            raise AssertionError(
                f"gpui-app exited ({rc}): {stderr_log.read_text(encoding='utf-8', errors='replace')}"
            )
        if db_path.is_file():
            try:
                with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                    cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                    if cnt >= min_rows:
                        return proc, db_path
            except Exception:
                pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for {db_path}")


@e2e_test(tier=2, area="FA2")
class TestFa2SqliteSearchEdge(unittest.TestCase):
    """Boundary, negative, and corner cases for SQLite v3 schema, FTS5, locking, and tags."""

    def test_t2_fa2_01_empty_library_clean_initialization(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "readme.txt").write_text("no images here", encoding="utf-8")
            proc, db_path = _spawn_gpui_wait_db(ws, gpui.path, ws.library_dir, min_rows=0)
            time.sleep(0.8)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_normalized_paths()
                oracle.assert_no_orphans()
                for tbl in ("images", "image_prompts", "image_raw", "image_tags", "tag_counts"):
                    cnt = oracle.conn.execute(f"SELECT COUNT(*) FROM {tbl}").fetchone()[0]
                    self.assertEqual(cnt, 0, f"Expected 0 rows in {tbl} for empty library")

    def test_t2_fa2_02_fts5_special_chars_negation_and_unicode_queries(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "ko.png").write_bytes(make_a1111_png(positive=UNICODE_PROMPTS[0]))
            (ws.library_dir / "jp.png").write_bytes(make_a1111_png(positive=UNICODE_PROMPTS[2]))
            (ws.library_dir / "special.png").write_bytes(
                make_a1111_png(positive='1girl, c++, "quoted_style", high-contrast')
            )

            proc, db_path = _spawn_gpui_wait_db(ws, gpui.path, ws.library_dir, min_rows=3)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                ko_hits = {r["name"] for r in oracle.query_fts('"별빛 밤하늘"')}
                self.assertIn("ko.png", ko_hits)
                jp_hits = {r["name"] for r in oracle.query_fts("桜並木")}
                self.assertIn("jp.png", jp_hits)

            norm_lib = str(ws.library_dir).replace("\\", "/")
            probe_rs = f"""
use comfy_core::db::DB;
use comfy_core::types::SortMethod;
use std::path::Path;

fn names(db: &DB, folder: &str, q: &str) -> Vec<String> {{
    db.search_advanced(folder, q, "", "", SortMethod::Newest, false)
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect()
}}

fn main() {{
    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let folder = {json.dumps(norm_lib)};
    assert_eq!(names(&db, folder, "별빛"), vec!["ko.png"]);
    assert_eq!(names(&db, folder, "桜並木"), vec!["jp.png"]);
    assert_eq!(names(&db, folder, "c++"), vec!["special.png"]);
    assert_eq!(names(&db, folder, "high-contrast"), vec!["special.png"]);
    assert_eq!(names(&db, folder, "\\"quoted_style\\""), vec!["special.png"]);
    // Malformed FTS syntax / unbalanced quotes must be safely quoted and never error
    assert!(names(&db, folder, "foo\\"bar OR NOT (baz)*").is_empty());
    // 1-2 char short term falls back to LIKE safely
    assert_eq!(names(&db, folder, "c+"), vec!["special.png"]);
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))

    def test_t2_fa2_03_clear_database_and_concurrent_dbstate_reads_no_sqlite_busy(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            generate_corpus_10k(ws.library_dir, count=300, subdirs=4, batch_size=5)
            proc, db_path = _spawn_gpui_wait_db(
                ws, gpui.path, ws.library_dir, min_rows=50, recursive=True, timeout=30.0
            )
            try:
                def _ro_reader(_idx: int) -> int:
                    with SqliteV3Oracle(db_path, timeout=2.0) as oracle:
                        with self.assertRaises(sqlite3.OperationalError):
                            oracle.conn.execute("DELETE FROM images")
                        return int(oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0])

                with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
                    counts = list(pool.map(_ro_reader, range(24)))
                self.assertTrue(all(c >= 0 for c in counts))
            finally:
                ws.tracker.terminate(proc)

            norm_lib = str(ws.library_dir).replace("\\", "/")
            probe_rs = f"""
use comfy_core::db::DbState;
use std::path::Path;
use std::sync::Arc;
use std::thread;

fn main() {{
    let state = Arc::new(DbState::open(Path::new({json.dumps(str(ws.app_data_dir))})).unwrap());
    let lib = {json.dumps(norm_lib)}.to_string();

    let mut handles = Vec::new();
    for _ in 0..6 {{
        let st = Arc::clone(&state);
        let folder = lib.clone();
        handles.push(thread::spawn(move || {{
            for _ in 0..10 {{
                let rows = st.read(|db| db.get_images_in_folder_fast(&folder, true).map_err(|e| e.to_string())).unwrap();
                assert!(rows.len() <= 300);
            }}
        }}));
    }}

    // Clear database concurrently while WAL readers run -> zero SQLITE_BUSY
    state.clear().unwrap();
    for h in handles {{
        h.join().unwrap();
    }}

    let remaining = state.read(|db| {{
        let mut counts = Vec::new();
        for tbl in ["images", "image_prompts", "image_raw", "image_tags", "tag_counts", "image_fts"] {{
            let c: i64 = db.conn.query_row(&format!("SELECT COUNT(*) FROM {{tbl}}"), [], |r| r.get(0)).map_err(|e| e.to_string())?;
            counts.push(c);
        }}
        Ok(counts)
    }}).unwrap();
    assert_eq!(remaining, vec![0, 0, 0, 0, 0, 0]);
    println!("{{}}", "{{\\"ok\\": true}}");
}}
"""
            res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertTrue(res.get("ok"))

    def test_t2_fa2_04_unc_drive_root_normalization_and_sibling_prefix_exclusion(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            for rel in (
                "day/a.png",
                "day/sub/b.png",
                "day-old/c.png",
                "day.bak/d.png",
                "day0/e.png",
                "DAY/upper/f.png",
            ):
                p = ws.library_dir / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(make_a1111_png(positive=f"1girl, {p.stem}"))

            proc, db_path = _spawn_gpui_wait_db(
                ws, gpui.path, ws.library_dir, min_rows=6, recursive=True
            )
            ws.tracker.terminate(proc)

            day_prefix = str(ws.library_dir / "day").replace("\\", "/")
            with SqliteV3Oracle(db_path) as oracle:
                oracle.assert_normalized_paths()
                rows = oracle.conn.execute(
                    "SELECT path FROM images WHERE folder = ? OR folder LIKE ? || '/%'",
                    (day_prefix, day_prefix),
                ).fetchall()
                matched_names = {Path(r["path"]).name for r in rows}
                self.assertEqual(matched_names, {"a.png", "b.png", "f.png"})

            probe_rs = f"""
use comfy_core::db::DB;
use comfy_core::{{normalize_folder_scope, scope_bounds}};
use std::path::Path;

fn main() {{
    assert_eq!(normalize_folder_scope("C:/"), "C:/");
    assert_eq!(normalize_folder_scope("//nas/share/"), "//nas/share");
    assert_eq!(scope_bounds("C:/"), ("C:/".into(), "C:/".into(), "C:0".into()));
    assert_eq!(scope_bounds("//nas/share/"), ("//nas/share".into(), "//nas/share/".into(), "//nas/share0".into()));

    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let imgs = db.get_images_in_folder_fast({json.dumps(day_prefix)}, true).unwrap();
    let names: Vec<String> = imgs.into_iter().map(|i| i.name).collect();
    println!("{{}}", serde_json::to_string(&names).unwrap());
}}
"""
            probe_names = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertEqual(set(probe_names), {"a.png", "b.png", "f.png"})

    def test_t2_fa2_05_zero_tag_over_10k_tag_and_reindex_no_double_count(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            # 0-tag plain PNG
            zero_path = ws.library_dir / "zero_tags.png"
            zero_path.write_bytes(make_png(24, 24))
            # >10,500-tag boundary PNG
            huge_tags = ", ".join(f"tag_{i:05d}" for i in range(10_500))
            huge_path = ws.library_dir / "huge_tags.png"
            huge_path.write_bytes(make_a1111_png(positive=huge_tags))
            # Duplicate tag & reindex overwrite target
            mut_path = ws.library_dir / "mutable.png"
            mut_path.write_bytes(make_a1111_png(positive="1girl, smile, smile"))

            proc1, db_path = _spawn_gpui_wait_db(ws, gpui.path, ws.library_dir, min_rows=3)
            ws.tracker.terminate(proc1)

            # Overwrite mutable.png with different prompt and newer mtime -> rescan
            new_mtime = time.time() + 10.0
            mut_path.write_bytes(make_a1111_png(positive="1girl, frown"))
            os.utime(mut_path, (new_mtime, new_mtime))

            proc2, db_path = _spawn_gpui_wait_db(ws, gpui.path, ws.library_dir, min_rows=3)
            mut_norm = str(mut_path).replace("\\", "/")
            deadline = time.monotonic() + 25.0
            reindexed = False
            while time.monotonic() < deadline:
                rc2 = proc2.poll()
                if rc2 is not None and rc2 != 0:
                    raise AssertionError(f"gpui-app crashed during reindex ({rc2})")
                try:
                    with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                        cur_tags = [
                            r[0]
                            for r in oracle.conn.execute(
                                "SELECT t.tag FROM image_tags t JOIN images i ON i.id = t.image_id WHERE i.path = ?",
                                (mut_norm,),
                            ).fetchall()
                        ]
                        if "frown" in cur_tags and "smile" not in cur_tags:
                            reindexed = True
                            break
                except sqlite3.OperationalError:
                    pass
                time.sleep(0.15)
            ws.tracker.terminate(proc2)
            self.assertTrue(reindexed, "Timed out waiting for mutable.png reindex to update tags to 'frown'")

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_no_orphans()

                zero_row = oracle.conn.execute(
                    "SELECT id, batch_key FROM images WHERE path = ?",
                    (str(zero_path).replace("\\", "/"),),
                ).fetchone()
                self.assertIsNotNone(zero_row)
                self.assertEqual(int(zero_row["batch_key"]), 0)
                zero_tag_cnt = oracle.conn.execute(
                    "SELECT COUNT(*) FROM image_tags WHERE image_id = ?",
                    (zero_row["id"],),
                ).fetchone()[0]
                self.assertEqual(zero_tag_cnt, 0)

                huge_tag_cnt = oracle.conn.execute(
                    "SELECT COUNT(*) FROM image_tags t JOIN images i ON i.id = t.image_id WHERE i.path = ?",
                    (str(huge_path).replace("\\", "/"),),
                ).fetchone()[0]
                self.assertEqual(huge_tag_cnt, 10_500)

                mut_norm = str(mut_path).replace("\\", "/")
                tags = [
                    r[0]
                    for r in oracle.conn.execute(
                        "SELECT t.tag FROM image_tags t JOIN images i ON i.id = t.image_id WHERE i.path = ?",
                        (mut_norm,),
                    ).fetchall()
                ]
                self.assertNotIn("smile", tags)
                self.assertIn("frown", tags)
                self.assertEqual(tags.count("1girl"), 1)
