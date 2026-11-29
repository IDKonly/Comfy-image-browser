"""Tier 1 E2E tests for FA2: SQLite v3 Database, Indexing & Search."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
import unittest
from pathlib import Path

from tests.e2e.fixtures.generator import (
    generate_corpus_10k,
    make_a1111_png,
    make_comfy_png,
    make_jpeg,
    make_png,
    make_webp,
)
from tests.e2e.fixtures.sample_prompts import RARE_SIMILARITY_TAGS
from tests.e2e.lib.oracles import MobileFeedClient, SqliteV3Oracle
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _cargo_env(ws: TempWorkspace, extra: dict[str, str] | None = None) -> dict[str, str]:
    merged: dict[str, str] = {}
    rustup_home = os.environ.get("RUSTUP_HOME", "").strip() or str(Path.home() / ".rustup")
    cargo_home = os.environ.get("CARGO_HOME", "").strip() or str(Path.home() / ".cargo")
    if Path(rustup_home).is_dir():
        merged["RUSTUP_HOME"] = rustup_home
    if Path(cargo_home).is_dir():
        merged["CARGO_HOME"] = cargo_home
    out = ws.env(merged)
    for key in ("APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME"):
        val = os.environ.get(key)
        if val:
            out[key] = val
    out.setdefault("SCCACHE_SERVER_PORT", "4231")
    if not out["SCCACHE_SERVER_PORT"].strip():
        out["SCCACHE_SERVER_PORT"] = "4231"
    sccache_dir = os.environ.get("SCCACHE_DIR", "").strip()
    if sccache_dir:
        out["SCCACHE_DIR"] = sccache_dir
    if extra:
        out.update(extra)
    return out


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
            '[package]\nname = "e2e_fa2_probe"\nversion = "0.1.0"\nedition = "2021"\n\n'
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
    expected_img_cols = {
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
    }
    testcase.assertTrue(
        expected_img_cols.issubset(img_cols),
        f"images missing columns: {sorted(expected_img_cols - img_cols)}",
    )
    testcase.assertNotIn("raw", img_cols, "raw must be split into image_raw")
    testcase.assertNotIn("prompt", img_cols, "full prompt must be split into image_prompts")

    prompt_cols = cols("image_prompts")
    testcase.assertTrue(
        {"image_id", "prompt", "negative_prompt", "enhanced_prompt"}.issubset(prompt_cols),
        f"Unexpected image_prompts columns: {sorted(prompt_cols)}",
    )
    raw_cols = cols("image_raw")
    testcase.assertTrue(
        {"image_id", "raw_metadata"}.issubset(raw_cols),
        f"Unexpected image_raw columns: {sorted(raw_cols)}",
    )
    tag_cols = cols("image_tags")
    testcase.assertTrue(
        {"image_id", "tag"}.issubset(tag_cols),
        f"Unexpected image_tags columns: {sorted(tag_cols)}",
    )
    tc_cols = cols("tag_counts")
    testcase.assertTrue(
        {"tag", "count"}.issubset(tc_cols),
        f"Unexpected tag_counts columns: {sorted(tc_cols)}",
    )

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

    testcase.assertIn("path", nocase_indexed_cols, "Missing COLLATE NOCASE index on images(path)")
    testcase.assertIn("folder", nocase_indexed_cols, "Missing COLLATE NOCASE index on images(folder)")


def _assert_comfy_batch_keys(testcase: unittest.TestCase, oracle: SqliteV3Oracle) -> None:
    """Enforce `batch_key` consistency joining `image_prompts` (`db.rs` schema)."""
    rows = oracle.conn.execute(
        "SELECT COALESCE(p.prompt, '') AS prompt, i.batch_key "
        "FROM images i LEFT JOIN image_prompts p ON p.image_id = i.id"
    ).fetchall()
    by_prompt: dict[str, set[int]] = {}
    for r in rows:
        trimmed = str(r["prompt"] or "").strip()
        bk = int(r["batch_key"] or 0)
        if not trimmed:
            testcase.assertEqual(bk, 0, f"Empty prompt should have batch_key=0, got {bk!r}")
            continue
        testcase.assertNotEqual(bk, 0, f"Non-empty prompt missing batch_key: {trimmed!r}")
        by_prompt.setdefault(trimmed, set()).add(bk)
    for prompt, keys in by_prompt.items():
        testcase.assertEqual(
            len(keys),
            1,
            f"Identical trimmed prompt produced inconsistent batch_keys {keys}: {prompt!r}",
        )


def _spawn_gpui_and_wait_db(
    ws: TempWorkspace,
    gpui_path: Path,
    folder: Path,
    *,
    port: int | None = None,
    min_rows: int = 1,
    timeout: float = 25.0,
) -> tuple[subprocess.Popen[bytes], Path]:
    stdout_log = ws.temp_dir / f"gpui_fa2_out_{time.monotonic_ns()}.log"
    stderr_log = ws.temp_dir / f"gpui_fa2_err_{time.monotonic_ns()}.log"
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
            err_txt = stderr_log.read_text(encoding="utf-8", errors="replace")
            raise AssertionError(f"gpui-app exited with code {rc}: {err_txt}")
        if db_path.is_file():
            try:
                with SqliteV3Oracle(db_path, timeout=1.0) as oracle:
                    cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                    if cnt >= min_rows:
                        if port is None or MobileFeedClient("127.0.0.1", port).get_state().status == 200:
                            return proc, db_path
            except Exception:
                pass
        time.sleep(0.15)
    raise AssertionError(f"Timed out waiting for >= {min_rows} rows in {db_path}")


@e2e_test(tier=1, area="FA2")
class TestFa2SqliteSearch(unittest.TestCase):
    """Happy-path opaque-box tests for SQLite v3 schema, paths, FTS5, batch_key & similarity."""

    def test_t1_fa2_01_v3_schema_wal_tables_and_dimensions_on_scan(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            (ws.library_dir / "comfy.png").write_bytes(
                make_comfy_png(
                    positive="1girl, silver hair, lantern",
                    negative="lowres",
                    width=80,
                    height=48,
                )
            )
            (ws.library_dir / "a1111.png").write_bytes(
                make_a1111_png(
                    positive="1boy, knight, sunset",
                    negative="blurry",
                    width=64,
                    height=96,
                )
            )
            (ws.library_dir / "shot.webp").write_bytes(
                make_webp(72, 54, parameters="landscape, aurora\nSteps: 20, Size: 72x54")
            )
            (ws.library_dir / "photo.jpg").write_bytes(
                make_jpeg(40, 30, parameters="cyberpunk street, neon rain\nSteps: 22, Size: 40x30")
            )

            proc, db_path = _spawn_gpui_and_wait_db(ws, gpui.path, ws.library_dir, min_rows=4)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_normalized_paths()
                oracle.assert_no_orphans()

                rows = {
                    r["name"]: (r["width"], r["height"])
                    for r in oracle.conn.execute("SELECT name, width, height FROM images").fetchall()
                }
                self.assertEqual(rows["comfy.png"], (80, 48))
                self.assertEqual(rows["a1111.png"], (64, 96))
                self.assertEqual(rows["shot.webp"], (72, 54))
                self.assertEqual(rows["photo.jpg"], (40, 30))

                prompts_rows = {
                    r["name"]: (r["prompt"], r["negative_prompt"])
                    for r in oracle.conn.execute(
                        "SELECT i.name, p.prompt, p.negative_prompt "
                        "FROM images i JOIN image_prompts p ON p.image_id = i.id"
                    ).fetchall()
                }
                self.assertGreaterEqual(len(prompts_rows), 4)
                self.assertIn("silver hair", str(prompts_rows["comfy.png"][0] or ""))
                self.assertIn("blurry", str(prompts_rows["a1111.png"][1] or ""))

                raw_cnt = oracle.conn.execute("SELECT COUNT(*) FROM image_raw").fetchone()[0]
                self.assertGreaterEqual(raw_cnt, 3)
                tag_cnt = oracle.conn.execute("SELECT COUNT(*) FROM image_tags").fetchone()[0]
                self.assertGreater(tag_cnt, 0)

    def test_t1_fa2_02_normalized_forward_slash_paths_and_nocase_indexes(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            nested = ws.library_dir / "SubDir" / "InnerCase"
            nested.mkdir(parents=True, exist_ok=True)
            img_path = nested / "Mixed_Name_01.png"
            img_path.write_bytes(make_a1111_png(positive="1girl, case test"))

            proc, db_path = _spawn_gpui_and_wait_db(ws, gpui.path, ws.library_dir, min_rows=1)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_normalized_paths()
                norm_lower = str(img_path).replace("\\", "/").lower()
                row = oracle.conn.execute(
                    "SELECT path, folder FROM images WHERE path = ?",
                    (norm_lower,),
                ).fetchone()
                self.assertIsNotNone(row, "COLLATE NOCASE lookup on images.path failed")
                self.assertNotIn("\\", row["path"])
                self.assertNotIn("\\", row["folder"])

    def test_t1_fa2_03_fts5_prompt_negative_tag_and_model_search(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "mobileServer": {
                            "enabled": True,
                            "port": port,
                            "localOnly": True,
                            "authorizedFolders": [norm_lib],
                        },
                    }
                ),
                encoding="utf-8",
            )

            specs = [
                ("img_aurora.png", "landscape, aurora_borealis", "bad_clouds", "animagineXL_v31"),
                ("img_knight.png", "1boy, silver_armor", "rusty_sword", "sd_xl_base_1.0"),
                ("img_cafe.png", "cozy_cafe, latte", "cold_coffee", "animagineXL_v31"),
                ("img_owl.png", "clockwork_owl, brass_gears", "plastic_wings", "ponyDiffusionV6"),
                ("img_shrine.png", "cherry_blossom, torii_gate", "winter_snow", "sd_xl_base_1.0"),
                ("img_space.png", "astronaut, nebula_core", "bad_clouds", "flux1_dev"),
            ]
            for fname, pos, neg, model in specs:
                (ws.library_dir / fname).write_bytes(
                    make_a1111_png(positive=pos, negative=neg, model=model)
                )

            proc, db_path = _spawn_gpui_and_wait_db(
                ws, gpui.path, ws.library_dir, port=port, min_rows=6
            )
            try:
                with SqliteV3Oracle(db_path) as oracle:
                    pos_hits = {r["name"] for r in oracle.query_fts("clockwork_owl")}
                    self.assertEqual(pos_hits, {"img_owl.png"})

                    neg_hits = {r["name"] for r in oracle.query_fts("bad_clouds")}
                    self.assertEqual(neg_hits, {"img_aurora.png", "img_space.png"})

                    # `model` lives on `images.model` (COLLATE NOCASE), NOT in `image_fts`
                    model_hits = {
                        r["name"]
                        for r in oracle.conn.execute(
                            "SELECT name FROM images WHERE model = ? COLLATE NOCASE",
                            ("animaginexl_v31",),
                        ).fetchall()
                    }
                    self.assertEqual(model_hits, {"img_aurora.png", "img_cafe.png"})

                client = MobileFeedClient("127.0.0.1", port)
                resp = client.get_images(norm_lib, q="aurora_borealis")
                self.assertEqual(resp.status, 200)
                names = {item["name"] for item in resp.json().get("images", [])}
                self.assertEqual(names, {"img_aurora.png"})
            finally:
                ws.tracker.terminate(proc)

            probe_rs = f"""
use comfy_core::db::DB;
use comfy_core::types::SortMethod;
use std::path::Path;

fn main() {{
    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let hits = db.search_advanced({json.dumps(norm_lib)}, "", "animagineXL_v31", "", SortMethod::NameAsc, false).unwrap();
    let names: Vec<String> = hits.into_iter().map(|i| i.name).collect();
    println!("{{}}", serde_json::to_string(&names).unwrap());
}}
"""
            probe_names = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertEqual(set(probe_names), {"img_aurora.png", "img_cafe.png"})

    def test_t1_fa2_04_model_sampler_filter_and_batch_key_grouping(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace() as ws:
            same_prompt = "1girl, silver hair, moonlit balcony"
            (ws.library_dir / "b1_a.png").write_bytes(
                make_a1111_png(positive=same_prompt, sampler="Euler a", model="model_alpha")
            )
            (ws.library_dir / "b1_b.png").write_bytes(
                make_a1111_png(positive=f"  {same_prompt}  ", sampler="Euler a", model="model_alpha")
            )
            (ws.library_dir / "b1_c.png").write_bytes(
                make_a1111_png(positive=same_prompt, sampler="DPM++ 2M", model="model_beta")
            )
            (ws.library_dir / "b2_a.png").write_bytes(
                make_a1111_png(positive="1boy, cyber alley", sampler="DPM++ 2M", model="model_beta")
            )
            (ws.library_dir / "b2_b.png").write_bytes(
                make_a1111_png(positive="1boy, cyber alley", sampler="DDIM", model="model_gamma")
            )
            (ws.library_dir / "plain.png").write_bytes(make_png(32, 32))

            proc, db_path = _spawn_gpui_and_wait_db(ws, gpui.path, ws.library_dir, min_rows=6)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                _assert_comfy_batch_keys(self, oracle)

                rows = {
                    r["name"]: r["batch_key"]
                    for r in oracle.conn.execute("SELECT name, batch_key FROM images").fetchall()
                }
                self.assertEqual(rows["b1_a.png"], rows["b1_b.png"])
                self.assertEqual(rows["b1_a.png"], rows["b1_c.png"])
                self.assertEqual(rows["b2_a.png"], rows["b2_b.png"])
                self.assertNotEqual(rows["b1_a.png"], rows["b2_a.png"])
                self.assertIn(rows["plain.png"], (None, 0, ""))

                models = {
                    r[0]
                    for r in oracle.conn.execute(
                        "SELECT DISTINCT model FROM images WHERE model IS NOT NULL AND model != ''"
                    ).fetchall()
                }
                samplers = {
                    r[0]
                    for r in oracle.conn.execute(
                        "SELECT DISTINCT sampler FROM images WHERE sampler IS NOT NULL AND sampler != ''"
                    ).fetchall()
                }
                self.assertEqual(models, {"model_alpha", "model_beta", "model_gamma"})
                self.assertEqual(samplers, {"Euler a", "DPM++ 2M", "DDIM"})

    def test_t1_fa2_05_rarest_tag_similarity_and_db_rebuild_no_orphans(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        comfy_core = TargetRegistry().require("comfy-core")
        cargo = TargetRegistry().require("cargo")
        assert gpui.path is not None and comfy_core.path is not None and cargo.path is not None

        with TempWorkspace() as ws:
            for idx in range(20):
                (ws.library_dir / f"common_{idx:02d}.png").write_bytes(
                    make_a1111_png(positive="1girl, solo, blue eyes, <lora:common_style:0.8>")
                )

            rare_tag = RARE_SIMILARITY_TAGS[0]
            (ws.library_dir / "rare_pair_1.png").write_bytes(
                make_a1111_png(positive=f"1girl, solo, {rare_tag}, <lora:common_style:0.8>")
            )
            (ws.library_dir / "rare_pair_2.png").write_bytes(
                make_a1111_png(positive=f"1boy, solo, {rare_tag}, <lora:common_style:0.8>")
            )

            proc, db_path = _spawn_gpui_and_wait_db(ws, gpui.path, ws.library_dir, min_rows=22)
            ws.tracker.terminate(proc)

            with SqliteV3Oracle(db_path) as oracle:
                _assert_comfy_v3_schema(self, oracle)
                oracle.assert_no_orphans()

                rare_rows = oracle.conn.execute(
                    "SELECT i.name FROM image_tags t JOIN images i ON i.id = t.image_id WHERE t.tag = ?",
                    (rare_tag,),
                ).fetchall()
                self.assertEqual({r["name"] for r in rare_rows}, {"rare_pair_1.png", "rare_pair_2.png"})

            norm_lib = str(ws.library_dir).replace("\\", "/")
            probe_rs = f"""
use comfy_core::db::DB;
use std::path::Path;

fn main() {{
    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let counts = db.get_tag_counts_for(&[
        "1girl".to_string(),
        "solo".to_string(),
        {json.dumps(rare_tag)}.to_string(),
    ]).unwrap();
    assert_eq!(counts.get({json.dumps(rare_tag.lower())}).copied(), Some(2));
    assert_eq!(counts.get("solo").copied(), Some(22));
    assert!(counts.get("1girl").copied().unwrap_or(0) >= 20);

    let candidates = db.search_similar_candidates(
        &[{json.dumps(norm_lib)}.to_string()],
        &[{json.dumps(rare_tag)}.to_string()],
    ).unwrap();
    let names: Vec<String> = candidates.into_iter().map(|i| i.name).collect();
    println!("{{}}", serde_json::to_string(&names).unwrap());
}}
"""
            similar_names = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertEqual(set(similar_names), {"rare_pair_1.png", "rare_pair_2.png"})

            # Delete DB to force clean rebuild from disk corpus
            db_path.unlink()
            for suffix in ("-wal", "-shm"):
                side = Path(str(db_path) + suffix)
                if side.exists():
                    side.unlink()

            proc2, db_path2 = _spawn_gpui_and_wait_db(ws, gpui.path, ws.library_dir, min_rows=22)
            ws.tracker.terminate(proc2)

            with SqliteV3Oracle(db_path2) as oracle2:
                _assert_comfy_v3_schema(self, oracle2)
                oracle2.assert_no_orphans()
                cnt = oracle2.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                self.assertEqual(cnt, 22)

        _ = generate_corpus_10k
