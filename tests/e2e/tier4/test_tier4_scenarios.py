"""Tier 4 E2E tests: 8 Real-World End-to-End Application Scenarios."""

from __future__ import annotations

import http.client
import json
import os
import re
import shutil
import socket
import sqlite3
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
    make_text_queue_png,
    make_webp,
)
from tests.e2e.fixtures.sample_prompts import TAXONOMY_PRESETS
from tests.e2e.lib.oracles import (
    ImageOracle,
    MobileFeedClient,
    SettingsOracle,
    SqliteV3Oracle,
)
from tests.e2e.lib.process_utils import wait_for_exit
from tests.e2e.lib.targets import TargetInfo, TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test, repo_root
from tests.e2e.tier1.test_fa5_workshop_batch import SAMPLE_TAG_DICT_CSV
from tests.e2e.tier1.test_fa7_ai_composer_ml import _seed_synthetic_suite, _v3_data_dir
from tests.e2e.tier1.test_fa8_mobile_nas_feed import _start_nas_feed
from tests.e2e.tier2.test_fa8_mobile_nas_feed_edge import _CdpClient
from tests.e2e.tier3.test_tier3_core_desktop_pairs import (
    _find_crop_output,
    _make_textured_comfy_png,
    _run_cargo_gpui_filtered,
    _run_comfy_probe,
    _spawn_gpui_and_wait,
)
from tests.e2e.tier3.test_tier3_prompt_mobile_pairs import run_tier34_rust_probe


def _node_cmd(info: TargetInfo, tool_name: str, *args: str) -> list[str]:
    assert info.path is not None
    if info.source == "path":
        return [str(info.path), "--no-install", tool_name, *args]
    return [str(info.path), *args]


class TestTier4Scenarios(unittest.TestCase):
    """Real-world end-to-end workload scenarios across all ComfyView feature areas."""

    @e2e_test(tier=4, area=("FA1", "FA2", "FA3", "FA9"))
    def test_t4_01_first_run_migration_and_library_onboarding(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace(prefix="t4_01_") as ws:
            # 1. Seed legacy files + mixed library + _Trash/_Keep trees
            (ws.app_data_dir / ".settings.json").write_text(
                json.dumps(
                    {
                        "workshop_filter": {
                            "exact_match": [],
                            "partial_match": ["watermark"],
                            "exceptions": ["best quality"],
                        },
                        "workshop_threshold": 0.6,
                    }
                ),
                encoding="utf-8",
            )
            exact_txt = ws.app_data_dir / "default_exact_exclusion.txt"
            exact_txt.write_text("masterpiece\nbest quality\n", encoding="utf-8")
            presets_dir = ws.app_data_dir / "classifier_presets"
            presets_dir.mkdir(parents=True, exist_ok=True)
            (presets_dir / "studio.json").write_text(
                json.dumps(
                    {
                        "subsets": [{"id": 1, "name": "Subject", "keywords": ["1girl"], "excludeKeywords": []}],
                        "wordGroups": [],
                        "registers": [],
                    }
                ),
                encoding="utf-8",
            )

            keep_p = ws.library_dir / "onboard_keep.png"
            trash_p = ws.library_dir / "onboard_trash.png"
            keep_p.write_bytes(make_a1111_png(positive="1girl, alpine_meadow, silver hair"))
            trash_p.write_bytes(make_comfy_png(positive="1boy, cyber_citadel, neon rain"))
            (ws.library_dir / "shot.webp").write_bytes(
                make_webp(64, 48, parameters="1girl, aurora_sky\nNegative prompt: lowres\nSteps: 20, Size: 64x48")
            )
            (ws.library_dir / "photo.jpg").write_bytes(make_jpeg(48, 36, parameters="1girl, cafe_latte"))
            (ws.library_dir / "_Trash").mkdir(exist_ok=True)
            (ws.library_dir / "_Keep").mkdir(exist_ok=True)
            (ws.library_dir / "_Trash" / "old_trash.png").write_bytes(make_png(16, 16))
            (ws.library_dir / "_Keep" / "old_keep.png").write_bytes(make_png(16, 16))

            # First launch performs 1-time legacy migration + scan
            proc1, _, _ = _spawn_gpui_and_wait(ws, gpui.path, [str(ws.library_dir)], min_db_rows=4)
            ws.tracker.terminate(proc1)

            s_oracle1 = SettingsOracle(ws.app_data_dir)
            s_oracle1.assert_no_temp_artifacts()
            s_oracle1.assert_no_plaintext_secrets()
            self.assertTrue(s_oracle1.data.get("migratedSources", {}).get("backendLegacyV1"))
            self.assertIn("studio", s_oracle1.data.get("classifier", {}).get("presets", {}))

            # Enable mobileServer & edit threshold + mutate legacy .txt -> 2nd launch must NOT overwrite
            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            updated = dict(s_oracle1.data)
            updated["workshop"] = dict(updated.get("workshop", {}))
            updated["workshop"]["threshold"] = 0.88
            updated["mobileServer"] = {
                "enabled": True,
                "port": port,
                "localOnly": True,
                "authorizedFolders": [norm_lib],
            }
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(updated, indent=2, ensure_ascii=False), encoding="utf-8"
            )
            exact_txt.write_text("should_not_overwrite\n", encoding="utf-8")

            proc2, _, _ = _spawn_gpui_and_wait(
                ws, gpui.path, [str(ws.library_dir)], min_db_rows=4, mobile_port=port
            )
            try:
                client = MobileFeedClient("127.0.0.1", port)
                # Keep + Trash + collision _1 Undo
                self.assertEqual(client.post_action("keep", path=str(keep_p).replace("\\", "/")).status, 200)
                self.assertTrue((ws.library_dir / "_Keep" / "onboard_keep.png").is_file())

                norm_trash = str(trash_p).replace("\\", "/")
                self.assertEqual(client.post_action("trash", path=norm_trash).status, 200)
                self.assertTrue((ws.library_dir / "_Trash" / "onboard_trash.png").is_file())
                colliding = make_png(32, 32, color=(210, 40, 40, 255))
                trash_p.write_bytes(colliding)
                self.assertEqual(
                    client.post_action("undo", path=norm_trash, prev_action="trash").status,
                    200,
                )
                self.assertEqual(trash_p.read_bytes(), colliding)
                self.assertTrue((ws.library_dir / "onboard_trash_1.png").is_file())
            finally:
                ws.tracker.terminate(proc2)

            s_oracle2 = SettingsOracle(ws.app_data_dir)
            self.assertAlmostEqual(float(s_oracle2.data["workshop"]["threshold"]), 0.88, places=2)
            self.assertNotIn(
                "should_not_overwrite",
                s_oracle2.data["workshop"]["filter"]["exact_match"],
            )

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as db_oracle:
                db_oracle.assert_v3_schema()
                db_oracle.assert_normalized_paths()
                db_oracle.assert_no_orphans()
                self.assertEqual(
                    {r["name"] for r in db_oracle.query_fts("aurora_sky")},
                    {"shot.webp"},
                )
                all_names = {r["name"] for r in db_oracle.conn.execute("SELECT name FROM images").fetchall()}
                self.assertNotIn("old_trash.png", all_names)
                self.assertNotIn("old_keep.png", all_names)

    @e2e_test(tier=4, area=("FA4", "FA3", "FA9"))
    def test_t4_02_creator_asset_optimization_pipeline(self) -> None:
        gpui = TargetRegistry().require("gpui-app")
        assert gpui.path is not None

        with TempWorkspace(prefix="t4_02_") as ws:
            queue_p = ws.library_dir / "queue_500.png"
            raw_queue = make_text_queue_png(
                queue_lines=500,
                active_idx=3,
                positive="1girl, starry sky, lantern, masterpiece",
            )
            queue_p.write_bytes(raw_queue)
            old_mtime = 1_680_000_000.0
            os.utime(queue_p, (old_mtime, old_mtime))
            before_insp = ImageOracle.parse_png(queue_p)
            before_size = queue_p.stat().st_size

            (ws.library_dir / "_Trash").mkdir(exist_ok=True)
            trash_q = ws.library_dir / "_Trash" / "untouched.png"
            trash_bytes = make_text_queue_png(queue_lines=200, positive="1girl, untouched")
            trash_q.write_bytes(trash_bytes)

            korean_png = ws.library_dir / "korean_art.png"
            korean_png.write_bytes(_make_textured_comfy_png("1girl, 별빛 야경, silver hair"))
            (ws.library_dir / "shot.jpg").write_bytes(make_jpeg(64, 48, parameters="1boy, sunset"))
            (ws.library_dir / "meta.webp").write_bytes(make_webp(64, 64, parameters="1girl, sakura"))

            # 1. Shrink dry-run preserves exact bytes & mtime
            dry = subprocess.run(
                [str(gpui.path), "shrink", "--folder", str(ws.library_dir), "--dry-run"],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(dry.returncode, 0, dry.stderr)
            self.assertEqual(queue_p.read_bytes(), raw_queue)
            ImageOracle.assert_mtime_preserved(queue_p, old_mtime)

            # 2. Shrink apply preserves IDAT & mtime, shrinks queue_500.png, leaves _Trash untouched
            sh = subprocess.run(
                [str(gpui.path), "shrink", "--folder", str(ws.library_dir)],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(sh.returncode, 0, sh.stderr)
            after_insp = ImageOracle.parse_png(queue_p)
            after_insp.assert_text_queue_shrunk("1girl, starry sky, lantern, masterpiece")
            self.assertLess(queue_p.stat().st_size, before_size)
            self.assertEqual(after_insp.idat_sha256, before_insp.idat_sha256)
            ImageOracle.assert_mtime_preserved(queue_p, old_mtime)
            self.assertEqual(trash_q.read_bytes(), trash_bytes)

            # 3. Batch crop OOB -> 96x96 + Convert to lossless WebP with Korean EXIF
            crop_out = ws.output_dir / "crop_out"
            webp_out = ws.output_dir / "webp_out"
            crop_out.mkdir(parents=True, exist_ok=True)
            webp_out.mkdir(parents=True, exist_ok=True)

            cr = subprocess.run(
                [
                    str(gpui.path),
                    "batch-crop",
                    "--input",
                    str(korean_png),
                    "--output-dir",
                    str(crop_out),
                    "--x",
                    "-16",
                    "--y",
                    "-16",
                    "--width",
                    "96",
                    "--height",
                    "96",
                ],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(cr.returncode, 0, cr.stderr)
            ImageOracle.assert_dimensions(_find_crop_output(korean_png, crop_out), 96, 96)

            cv = subprocess.run(
                [
                    str(gpui.path),
                    "convert",
                    "--input",
                    str(korean_png),
                    "--output-dir",
                    str(webp_out),
                    "--format",
                    "webp",
                    "--quality",
                    "100",
                ],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=30,
                check=False,
            )
            self.assertEqual(cv.returncode, 0, cv.stderr)
            webp_insp = ImageOracle.parse_webp(webp_out / "korean_art.webp")
            self.assertIsNotNone(webp_insp.exif)
            assert webp_insp.exif is not None
            self.assertIn("별빛 야경", webp_insp.exif.parameters)

            # 4. Index optimized outputs into .image_manager_v3.db via GPUI
            proc, _, _ = _spawn_gpui_and_wait(ws, gpui.path, [str(webp_out)], min_db_rows=1)
            ws.tracker.terminate(proc)
            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                hits = {r["name"] for r in oracle.query_fts('"별빛 야경"')}
                self.assertIn("korean_art.webp", hits)

    @e2e_test(tier=4, area=("FA5", "FA6", "FA1"))
    def test_t4_03_prompt_studio_end_to_end_authoring(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        reg.require("comfy-core")
        reg.require("cargo")

        with TempWorkspace(prefix="t4_03_") as ws:
            p1 = ws.library_dir / "sfw_1.png"
            p2 = ws.library_dir / "sfw_2.png"
            p3 = ws.library_dir / "nsfw_1.png"
            p1.write_bytes(
                make_a1111_png(
                    positive="1girl, aris (blue archive), blonde hair, plaid dress, serene night, lantern, best quality, masterpiece"
                )
            )
            p2.write_bytes(
                make_comfy_png(
                    positive="1girl, aris (blue archive), black hair, blue skirt, starry sky, lantern, best quality, text watermark"
                )
            )
            p3.write_bytes(
                make_a1111_png(
                    positive="1girl, nsfw, nude, red dress, serene night, best quality, masterpiece"
                )
            )

            out_dir = ws.output_dir / "studio_batch"
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t4_03_prompt_studio_authoring",
                {
                    "app_data_dir": str(ws.app_data_dir),
                    "source_folder": str(ws.library_dir),
                    "output_dir": str(out_dir),
                    "paths": [str(p1), str(p2), str(p3)],
                    "tag_dict_csv": (
                        SAMPLE_TAG_DICT_CSV
                        + "\nplaid dress,0,50000,\nblue skirt,0,50000,\nred dress,0,50000,\ndress,0,600000,\nskirt,0,500000,\n"
                    ),
                    "settings_patch": {
                        "workshop": {
                            "threshold": 0.5,
                            "filter": {
                                "partial_match": ["watermark"],
                                "exact_match": ["masterpiece", "best quality"],
                                "exceptions": ["best quality"],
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
                                "drop_categories": ["character"],
                                "identity_groups": ["hair"],
                                "abstract_facets": ["color:hair"],
                                "min_post_count": 0,
                                "result_order": "source",
                                "order_seed": 0,
                            },
                        },
                        "classifier": {
                            "lastPreset": "studio",
                            "presets": {
                                "studio": {
                                    "subsets": [
                                        {"id": 1, "name": "Subject", "keywords": ["1girl"], "excludeKeywords": []},
                                        {"id": 2, "name": "Atmosphere", "keywords": ["{mood}"], "excludeKeywords": []},
                                    ],
                                    "wordGroups": [
                                        {"id": 10, "name": "mood", "words": list(TAXONOMY_PRESETS["variables"]["mood"])},
                                    ],
                                    "registers": [],
                                }
                            },
                        },
                    },
                    "registers": [
                        {"id": 100, "name": "explicit", "keywords": ["nsfw", "nude"], "excludeKeywords": [], "isFallback": False},
                        {"id": 200, "name": "daily", "keywords": [], "excludeKeywords": [], "isFallback": True},
                    ],
                    "recombine_options": {
                        "vary": ["clothing", "concept"],
                        "seed": 17,
                        "count": 4,
                        "keepQuality": True,
                        "outfitPieces": False,
                        "minorTagCap": 0,
                        "pinnedCharacter": ["silver hair", "blue eyes"],
                        "pinPolicy": "pinWins",
                        "excludeTags": ["lantern"],
                        "excludeContains": [],
                        "excludeExceptions": [],
                        "disabledRules": [],
                        "decolour": {"enabled": True, "stripPatterns": True, "stripMaterials": False},
                        "recolour": {"enabled": True, "scheme": "monochrome", "minTagCount": 1},
                    },
                },
            )

            s_oracle = SettingsOracle(ws.app_data_dir)
            s_oracle.assert_no_temp_artifacts()
            s_oracle.assert_no_plaintext_secrets()

            batch = res["batch"]
            self.assertEqual(batch["totalLines"], 3)
            self.assertEqual(batch["laneCounts"], {"sfw": 2, "nsfw": 1})
            saved_names = [Path(p).name for p in batch["savedFiles"]]
            for name in saved_names:
                self.assertRegex(name, r"^\d{6}_")
            self.assertIn("261129_raw.txt", saved_names)
            self.assertTrue(any(n.startswith("261129_sfw_") for n in saved_names))
            self.assertTrue(any(n.startswith("261129_nsfw_") for n in saved_names))

            raw_text = (out_dir / "261129_raw.txt").read_text(encoding="utf-8")
            self.assertIn("best quality", raw_text)
            self.assertNotIn("masterpiece", raw_text)
            self.assertNotIn("text watermark", raw_text)
            self.assertNotIn("aris (blue archive)", raw_text)

            self.assertIn(100, res["registerIds"])
            self.assertIn(200, res["registerIds"])
            self.assertEqual(len(res["recombined"]), 4)
            for out in res["recombined"]:
                self.assertIn("silver hair", out)
                self.assertIn("blue eyes", out)
                self.assertNotIn("lantern", out)
                self.assertNotIn("plaid", out)
                self.assertNotIn("{,}", out)

            self.assertGreater(res["extraRulesWritten"], res["baseRulesWritten"])

    @e2e_test(tier=4, area=("FA7", "FA5", "FA1"))
    def test_t4_04_ai_composer_resident_worker_lifecycle(self) -> None:
        reg = TargetRegistry()
        reg.require("prompt-engine")
        reg.require("ml-worker")
        reg.require("v3-lora-retrain")
        py_info = reg.require("python")
        reg.require("cargo")
        assert py_info.path is not None

        with TempWorkspace(prefix="t4_04_") as ws:
            v3_dir = _v3_data_dir(ws)
            suite_dir = v3_dir / "lm_lora_suite"
            kb_dir = v3_dir / "kb"
            kb_dir.mkdir(parents=True, exist_ok=True)
            critic_path = kb_dir / "failure_ml.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            # Seed snapshot prev_20261129_120000 + an extra orphan qwen_reranker.pt in active kb_dir
            snap_name = "prev_20261129_120000"
            snap_dir = suite_dir / snap_name
            snap_dir.mkdir(parents=True, exist_ok=True)
            for fname in ("corpus.json", "best.pt", "lora_ts.pt", "lora_keep.pt", "lora_fail.pt", "policy.json"):
                shutil.copy2(suite_dir / fname, snap_dir / fname)
            shutil.copy2(critic_path, snap_dir / "failure_ml.pt")
            snap_corpus_bytes = b'{"version": "snapshot_restored"}'
            (snap_dir / "corpus.json").write_bytes(snap_corpus_bytes)
            active_corpus_bytes = (suite_dir / "corpus.json").read_bytes()
            (kb_dir / "qwen_reranker.pt").write_bytes(b"ACTIVE_ORPHAN_RERANKER")

            composer_app_data = ws.app_data_dir / "com.kill9.comfyview"
            res = run_tier34_rust_probe(
                ws,
                reg,
                "t4_04_resident_worker_lifecycle",
                {
                    "app_data_dir": str(composer_app_data),
                    "data_dir": str(v3_dir),
                    "kb_dir": str(kb_dir),
                    "tools_dir": str(reg.tools_dir),
                    "python": str(py_info.path),
                    "snapshot_name": snap_name,
                    "filter": {
                        "partial_match": [],
                        "exact_match": ["school uniform", "blue eyes"],
                        "exceptions": ["blue eyes"],
                        "max_words": 5,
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
                    },
                },
            )

            worker_pid = int(res["pid"])
            self.assertGreater(worker_pid, 0)
            self.assertEqual(res["effectiveBans"], ["classroom", "school uniform"])
            self.assertEqual(len(res["prompts1"]), 8)
            for p in res["prompts1"]:
                tags = [t.strip().lower() for t in p.split(",")]
                self.assertNotIn("classroom", tags)
                self.assertNotIn("school uniform", tags)
            self.assertTrue(res["loadedAfterProduce1"])
            self.assertEqual(res["loadedAfterIdle"], [])
            self.assertEqual(len(res["prompts2"]), 4)

            # Confirm Win32 Job Object cancel terminated the Python worker with zero zombies
            self.assertTrue(
                wait_for_exit(worker_pid, timeout=5.0),
                f"Worker PID {worker_pid} still alive after cancel_active_ml",
            )
            ws.tracker.assert_no_zombies(extra_pids=(worker_pid,), timeout=2.0)

            rb = res["rollback"]
            self.assertEqual(rb["status"], "rolled_back")
            self.assertEqual(rb["restored"], snap_name)
            self.assertTrue(str(rb["backup"]).startswith("prev_before_rollback_"))
            self.assertIn("qwen_reranker.pt", rb["removedOrphans"])
            self.assertFalse((kb_dir / "qwen_reranker.pt").exists())
            self.assertEqual((suite_dir / "corpus.json").read_bytes(), snap_corpus_bytes)
            self.assertEqual((suite_dir / rb["backup"] / "corpus.json").read_bytes(), active_corpus_bytes)
            self.assertEqual([p.name for p in suite_dir.iterdir() if p.name.endswith(".tmp")], [])

            snap_names = [s["name"] for s in res["retrainStatus"]["snapshots"]]
            self.assertIn(snap_name, snap_names)
            self.assertIn(rb["backup"], snap_names)

            con = sqlite3.connect(str(v3_dir / "v3.sqlite"))
            try:
                tbls = {
                    r[0]
                    for r in con.execute(
                        "SELECT name FROM sqlite_master WHERE type='table'"
                    ).fetchall()
                }
                self.assertIn("retrain_history", tbls)
            finally:
                con.close()

    @e2e_test(tier=4, area=("FA8", "FA3", "FA1"))
    def test_t4_05_remote_mobile_triage_and_live_sse_feed(self) -> None:
        reg = TargetRegistry()
        nas_info = reg.require("nas-feed")
        browser_info = reg.require("browser")
        assert nas_info.path is not None and browser_info.path is not None

        password = "remote-triage-password-2026"
        with TempWorkspace(prefix="t4_05_") as ws:
            root = ws.nas_root_dir
            bulk_dir = root / "bulk_unindexed"
            bulk_dir.mkdir(parents=True, exist_ok=True)
            tiny_png = make_png(8, 8)
            for idx in range(605):
                (bulk_dir / f"bulk_{idx:04d}.png").write_bytes(tiny_png)

            sfw_keep = root / "sfw_keep.png"
            sfw_trash = root / "sfw_trash.png"
            nsfw_item = root / "nsfw_item.png"
            sfw_keep.write_bytes(make_a1111_png(positive="1girl, cafe, latte", width=48, height=48))
            sfw_trash.write_bytes(make_a1111_png(positive="1girl, lantern, night", width=48, height=48))
            nsfw_item.write_bytes(make_a1111_png(positive="1girl, nsfw, nude", width=48, height=48))

            port = alloc_port()
            nas_proc, _, _ = _start_nas_feed(
                ws,
                nas_info.path,
                roots=[root],
                port=port,
                password=password,
                nsfw_tags="nsfw,nude,explicit",
            )
            client = MobileFeedClient("127.0.0.1", port)

            # 1. Host guard & Auth
            self.assertEqual(client.get_state(host_header=f"evil.example.com:{port}").status, 403)
            self.assertEqual(client.get_state().status, 401)
            login_resp = client.login(password)
            self.assertEqual(login_resp.status, 303)
            self.assertIn("HttpOnly", login_resp.headers.get("set-cookie", ""))
            st_resp = client.get_state()
            self.assertEqual(st_resp.status, 200)
            MobileFeedClient.assert_no_cors(st_resp)
            auth_root = st_resp.json()["authorizedFolders"][0]

            # 2. SFW filtering + >600 unjudged overflow hiding
            root_sfw = client.get_images(auth_root, sfw=True).json()
            root_names = {e["name"] for e in root_sfw["images"]}
            self.assertEqual(root_names, {"sfw_keep.png", "sfw_trash.png"})
            self.assertGreaterEqual(root_sfw["hiddenNsfw"], 1)

            bulk_sfw = client.get_images(str(Path(auth_root) / "bulk_unindexed"), sfw=True).json()
            self.assertEqual(bulk_sfw["images"], [])
            self.assertGreaterEqual(bulk_sfw["hiddenUnknown"], 605)

            # 3. Trash + collision _1 Undo
            trash_api = next(e["path"] for e in root_sfw["images"] if e["name"] == "sfw_trash.png")
            self.assertEqual(client.post_action("trash", path=trash_api).status, 200)
            self.assertTrue((root / "_Trash" / "sfw_trash.png").is_file())
            collision_bytes = make_png(32, 32, color=(15, 220, 40, 255))
            sfw_trash.write_bytes(collision_bytes)
            self.assertEqual(
                client.post_action("undo", path=trash_api, prev_action="trash").status,
                200,
            )
            self.assertEqual(sfw_trash.read_bytes(), collision_bytes)
            self.assertTrue((root / "sfw_trash_1.png").is_file())

            # 4. Live SSE feed with sfw=1
            with client.open_sse("/api/feed", query={"folder": auth_root, "sfw": "1"}, timeout=10.0) as sse:
                time.sleep(0.2)
                (root / "live_nsfw.png").write_bytes(make_a1111_png(positive="1girl, nsfw, explicit"))
                time.sleep(0.2)
                (root / "live_sfw.png").write_bytes(make_a1111_png(positive="1girl, cherry blossom"))
                ev = sse.next_event(timeout=8.0)
                self.assertEqual(ev.event, "new-image")
                self.assertEqual(ev.json()["name"], "live_sfw.png")
                with self.assertRaises(TimeoutError):
                    extra = sse.next_event(timeout=0.5)
                    self.fail(f"NSFW leaked over sfw=1 SSE: {extra}")

            # 5. Render SPA in headless Chrome CDP using authenticated cookie
            cdp_port = alloc_port()
            profile_dir = ws.temp_dir / "chrome_t4_05"
            profile_dir.mkdir(parents=True, exist_ok=True)
            chrome_proc = ws.spawn(
                [
                    str(browser_info.path),
                    "--headless=new",
                    "--disable-gpu",
                    "--no-sandbox",
                    "--disable-crash-reporter",
                    "--no-first-run",
                    "--no-default-browser-check",
                    f"--user-data-dir={profile_dir}",
                    f"--remote-debugging-port={cdp_port}",
                    "--remote-allow-origins=*",
                    f"http://127.0.0.1:{port}/",
                ],
                cwd=ws.repo_root,
                env=os.environ.copy(),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                ws_url: str | None = None
                end_t = time.monotonic() + 15.0
                while time.monotonic() < end_t:
                    try:
                        conn = http.client.HTTPConnection("127.0.0.1", cdp_port, timeout=2.0)
                        conn.request("GET", "/json/list")
                        targets = json.loads(conn.getresponse().read().decode("utf-8"))
                        conn.close()
                        tgt = next((t for t in targets if t.get("type") == "page"), None)
                        if tgt and "webSocketDebuggerUrl" in tgt:
                            ws_url = str(tgt["webSocketDebuggerUrl"])
                            break
                    except OSError:
                        pass
                    time.sleep(0.1)
                self.assertIsNotNone(ws_url)
                assert ws_url is not None

                with _CdpClient(ws_url, timeout=15.0) as cdp:
                    try:
                        cdp.call("Runtime.enable")
                        cdp.call("Page.enable")
                        cookie_val = (client.cookie or "").split("=", 1)[-1]
                        cdp.call(
                            "Network.setCookie",
                            {
                                "name": "cv_session",
                                "value": cookie_val,
                                "url": f"http://127.0.0.1:{port}/",
                                "httpOnly": True,
                            },
                        )
                        cdp.call("Page.reload", {"ignoreCache": True})
                        ready = False
                        end_r = time.monotonic() + 10.0
                        while time.monotonic() < end_r:
                            cnt = cdp.eval_js("document.querySelectorAll('#authList button, #authList > *').length")
                            if cnt and int(cnt) > 0:
                                ready = True
                                break
                            time.sleep(0.1)
                        self.assertTrue(ready, "Authenticated mobile SPA folder list did not render")
                        exceptions = [e for e in cdp.events if e.get("method") == "Runtime.exceptionThrown"]
                        self.assertEqual(exceptions, [])
                    finally:
                        try:
                            cdp.call("Browser.close")
                        except Exception:
                            pass
            finally:
                try:
                    chrome_proc.wait(timeout=5.0)
                except subprocess.TimeoutExpired:
                    ws.tracker.terminate(chrome_proc, timeout=5.0)
                ws.tracker.terminate(nas_proc, timeout=5.0)

    @e2e_test(tier=4, area=("FA9", "FA2", "FA3", "FA4"))
    def test_t4_06_multi_view_visual_inspection_and_compare_workflow(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t4_06_") as ws:
            ko_dir = ws.unicode_dir("한글_라이브러리/별빛 세트")
            norm_ko = str(ko_dir).replace("\\", "/")

            (ko_dir / "batch_01_a.png").write_bytes(
                make_comfy_png(positive="1girl, 별빛 밤하늘, silver hair", width=64, height=64)
            )
            (ko_dir / "batch_01_b.png").write_bytes(
                make_a1111_png(positive="1girl, 별빛 밤하늘, silver hair", width=96, height=48, chunk_type="iTXt")
            )
            (ko_dir / "batch_02.webp").write_bytes(
                make_webp(80, 80, parameters="1boy, castle_courtyard\nNegative prompt: lowres\nSteps: 22, Size: 80x80")
            )

            for view_mode in ("Single", "Batch", "Triage", "Compare"):
                for db_suffix in ("", "-wal", "-shm"):
                    stale_db = ws.app_data_dir / f".image_manager_v3.db{db_suffix}"
                    if stale_db.exists():
                        stale_db.unlink()
                port = alloc_port()
                (ws.app_data_dir / "settings.json").write_text(
                    json.dumps(
                        {
                            "session": {"recentFolders": [norm_ko]},
                            "viewer": {"viewMode": view_mode, "compareFollow": view_mode == "Compare"},
                            "mobileServer": {
                                "enabled": True,
                                "port": port,
                                "localOnly": True,
                                "authorizedFolders": [norm_ko],
                            },
                        }
                    ),
                    encoding="utf-8",
                )
                proc, _, stderr_log = _spawn_gpui_and_wait(
                    ws, gpui.path, [str(ko_dir)], min_db_rows=3, mobile_port=port
                )
                ws.tracker.terminate(proc)
                self.assertNotIn(
                    "panicked at",
                    stderr_log.read_text(encoding="utf-8", errors="replace").lower(),
                )

            with SqliteV3Oracle(ws.app_data_dir / ".image_manager_v3.db") as oracle:
                oracle.assert_v3_schema()
                oracle.assert_normalized_paths()
                oracle.assert_batch_keys()
                oracle.assert_no_orphans()
                raw_cnt = oracle.conn.execute("SELECT COUNT(*) FROM image_raw").fetchone()[0]
                self.assertGreaterEqual(raw_cnt, 2)

            poc_json = ws.temp_dir / "poc_t4_06.json"
            poc = subprocess.run(
                [str(gpui.path), "--poc-verify", "--json-out", str(poc_json)],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
                check=False,
            )
            self.assertEqual(
                poc.returncode,
                0,
                f"gpui-app --poc-verify failed (rc={poc.returncode}):\n{poc.stdout}\n{poc.stderr}",
            )
            self.assertTrue(json.loads(poc_json.read_text(encoding="utf-8")).get("all_passed"))

            for flt in ("view", "compare", "ime", "dialog"):
                _run_cargo_gpui_filtered(self, ws, cargo.path, flt)

    @e2e_test(tier=4, area=("FA2", "FA3", "FA4", "FA9"))
    def test_t4_07_10k_image_scale_and_responsiveness_benchmark_smoke(self) -> None:
        reg = TargetRegistry()
        gpui = reg.require("gpui-app")
        reg.require("comfy-core")
        cargo = reg.require("cargo")
        assert gpui.path is not None and cargo.path is not None

        with TempWorkspace(prefix="t4_07_") as ws:
            stats = generate_corpus_10k(ws.library_dir, count=10_000, subdirs=20, batch_size=5)
            self.assertEqual(stats.count, 10_000)

            port = alloc_port()
            norm_lib = str(ws.library_dir).replace("\\", "/")
            (ws.app_data_dir / "settings.json").write_text(
                json.dumps(
                    {
                        "session": {"recentFolders": [norm_lib]},
                        "viewer": {"recursive": True},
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

            t0 = time.monotonic()
            proc, _, _ = _spawn_gpui_and_wait(
                ws,
                gpui.path,
                [str(ws.library_dir)],
                min_db_rows=10_000,
                mobile_port=port,
                timeout=120.0,
            )
            index_elapsed = time.monotonic() - t0
            self.assertLess(index_elapsed, 120.0, f"10k indexing took {index_elapsed:.2f}s")

            db_path = ws.app_data_dir / ".image_manager_v3.db"
            try:
                client = MobileFeedClient("127.0.0.1", port)
                with SqliteV3Oracle(db_path) as oracle:
                    cnt = oracle.conn.execute("SELECT COUNT(*) FROM images").fetchone()[0]
                    self.assertEqual(cnt, 10_000)
                    fts_hits = oracle.query_fts("bioluminescent_jellyfish")
                    self.assertGreater(len(fts_hits), 0)
                    sample_path = str(fts_hits[0]["path"])

                th_t0 = time.monotonic()
                th_resp = client.get_thumb(sample_path, size=64)
                th_elapsed = time.monotonic() - th_t0
                self.assertEqual(th_resp.status, 200)
                self.assertLess(th_elapsed, 5.0)
                ImageOracle.parse_jpeg(th_resp.body)
            finally:
                ws.tracker.terminate(proc)

            self.assertEqual([p for p in ws.root.rglob("*.part") if p.is_file()], [])

            probe_rs = f"""
use comfy_core::db::DB;
use std::path::Path;

fn main() {{
    let db = DB::open(Path::new({json.dumps(str(db_path))})).unwrap();
    let hits = db.search_similar_candidates(
        &[{json.dumps(norm_lib)}.to_string()],
        &["bioluminescent_jellyfish".to_string()],
    ).unwrap();
    assert!(!hits.is_empty());
    println!("{{{{\\"count\\": {{}}}}}}", hits.len());
}}
"""
            sim_res = _run_comfy_probe(ws, cargo.path, probe_rs)
            self.assertGreater(int(sim_res["count"]), 0)

            poc_json = ws.temp_dir / "poc_10k.json"
            poc = subprocess.run(
                [str(gpui.path), "--poc-verify", "--json-out", str(poc_json)],
                cwd=str(ws.repo_root),
                env=ws.env(),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
                check=False,
            )
            self.assertEqual(
                poc.returncode,
                0,
                f"gpui-app --poc-verify failed (rc={poc.returncode}):\n{poc.stdout}\n{poc.stderr}",
            )
            self.assertTrue(json.loads(poc_json.read_text(encoding="utf-8")).get("all_passed"))

    @e2e_test(tier=4, area=("FA9", "FA8", "FA1"))
    def test_t4_08_clean_repo_hygiene_and_non_hanging_toolchain_gate(self) -> None:
        reg = TargetRegistry()
        reg.require("cargo-workspace")
        cargo = reg.require("cargo")
        tsc = reg.require("tsc")
        vitest = reg.require("vitest")
        assert cargo.path is not None

        root = repo_root()
        # 1. Phase 0 experiments/ isolation and Twitter/Generator deprecation removal
        self.assertTrue((root / "experiments" / "preference-lab" / "Cargo.toml").is_file())
        self.assertTrue((root / "experiments" / "autoloop").is_dir())
        self.assertTrue((root / "experiments" / "multicast").is_dir())
        self.assertGreaterEqual(len(list((root / "experiments" / "py").glob("*.py"))), 20)
        for dead in (
            root / "src-tauri" / "src" / "twitter.rs",
            root / "src" / "components" / "GeneratorPanel.tsx",
            root / "src" / "utils" / "promptGenerator.ts",
        ):
            self.assertFalse(dead.exists(), f"Deprecated file still exists: {dead}")
        self.assertEqual(list((root / "src-tauri" / "src").glob("*.py")), [])

        # 2. Non-hanging tsc & vitest even with ports 1420 & 1421 bound
        bound: list[socket.socket] = []
        try:
            for port in (1420, 1421):
                sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                try:
                    sock.bind(("127.0.0.1", port))
                    sock.listen(1)
                    bound.append(sock)
                except OSError:
                    sock.close()

            with TempWorkspace(prefix="t4_08_") as ws:
                tsc_proc = subprocess.run(
                    _node_cmd(tsc, "tsc", "--noEmit"),
                    cwd=str(root),
                    env=ws.cargo_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=90,
                    check=False,
                )
                self.assertEqual(tsc_proc.returncode, 0, f"tsc failed:\n{tsc_proc.stdout}\n{tsc_proc.stderr}")

                vitest_proc = subprocess.run(
                    _node_cmd(vitest, "vitest", "run"),
                    cwd=str(root),
                    env=ws.env({"VITEST": "1"}),
                    stdin=subprocess.DEVNULL,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=240,
                    check=False,
                )
                self.assertEqual(
                    vitest_proc.returncode,
                    0,
                    f"vitest failed:\n{vitest_proc.stdout}\n{vitest_proc.stderr}",
                )

                # 3. Cargo workspace + nas-feed + comfyview-gpui unit tests
                ws_test = subprocess.run(
                    [
                        str(cargo.path),
                        "test",
                        "--lib",
                        "-p",
                        "comfy-core",
                        "-p",
                        "prompt-engine",
                        "-p",
                        "mobile-core",
                    ],
                    cwd=str(root),
                    env=ws.cargo_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=600,
                    check=False,
                )
                self.assertEqual(ws_test.returncode, 0, f"{ws_test.stdout}\n{ws_test.stderr}")

                # Gate remaining binary/script transition checks on built targets
                reg.require("gpui-app")
                reg.require("nas-feed")

                nas_test = subprocess.run(
                    [str(cargo.path), "test", "--manifest-path", str(root / "nas-feed" / "Cargo.toml")],
                    cwd=str(root),
                    env=ws.cargo_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=600,
                    check=False,
                )
                self.assertEqual(nas_test.returncode, 0, f"{nas_test.stdout}\n{nas_test.stderr}")

                gpui_test = subprocess.run(
                    [
                        str(cargo.path),
                        "test",
                        "--lib",
                        "--manifest-path",
                        str(root / "apps" / "comfyview-gpui" / "Cargo.toml"),
                    ],
                    cwd=str(root),
                    env=ws.cargo_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=600,
                    check=False,
                )
                self.assertEqual(gpui_test.returncode, 0, f"{gpui_test.stdout}\n{gpui_test.stderr}")
        finally:
            for s in bound:
                try:
                    s.close()
                except OSError:
                    pass

        # 4. Final GPUI script transition & src-tauri archival check
        run_path = root / "run.bat"
        build_path = root / "build.bat"
        self.assertTrue(run_path.is_file(), f"Missing {run_path}")
        self.assertTrue(build_path.is_file(), f"Missing {build_path}")
        run_bat = run_path.read_text(encoding="utf-8", errors="replace").lower()
        build_bat = build_path.read_text(encoding="utf-8", errors="replace").lower()
        tauri_info = TargetRegistry(root).get("src-tauri", refresh=True)
        post_m24 = (
            os.environ.get("COMFYVIEW_E2E_POST_M24", "").strip() == "1"
            or tauri_info.status == "archived"
        )
        if post_m24:
            self.assertNotIn("tauri dev", run_bat)
            self.assertNotIn("tauri build", build_bat)
            self.assertTrue("comfyview-gpui" in run_bat or "cargo run" in run_bat)
            self.assertTrue("comfyview-gpui" in build_bat or "cargo build" in build_bat)
            self.assertEqual(tauri_info.status, "archived")
        else:
            gpui_info = reg.get("gpui-app", refresh=True)
            self.assertEqual(gpui_info.status, "ready")
            self.assertEqual(tauri_info.status, "ready")
            self.assertIn("tauri dev", run_bat)
            self.assertIn("tauri build", build_bat)
            self.assertNotIn("comfyview-gpui", run_bat)
            self.assertNotIn("comfyview-gpui", build_bat)
