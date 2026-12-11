"""Tier 1 E2E tests for FA7: AI Composer, ComfyUI HTTP & Resident ML Worker."""

from __future__ import annotations

import http.server
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import unittest
from pathlib import Path
from typing import Any

from tests.e2e.fixtures.generator import make_a1111_png, make_comfy_png, make_jpeg, make_png, make_webp
from tests.e2e.fixtures.sample_prompts import WORKSHOP_RULES
from tests.e2e.lib.oracles import JsonRpcClient
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test


def _v3_data_dir(ws: TempWorkspace) -> Path:
    return ws.app_data_dir / "com.kill9.comfyview" / "preference-lab" / "v3"


def _v3_env(
    ws: TempWorkspace,
    reg: TargetRegistry,
    extra: dict[str, str] | None = None,
) -> dict[str, str]:
    tools = str(reg.tools_dir)
    existing_pp = os.environ.get("PYTHONPATH", "")
    py_path = f"{tools}{os.pathsep}{existing_pp}" if existing_pp else tools
    overrides: dict[str, str] = {
        "PYTHONPATH": py_path,
        "COMFYVIEW_TOOLS_DIR": tools,
    }
    py = reg.get("python")
    if py.path is not None:
        overrides["COMFYVIEW_PYTHON"] = str(py.path)
    if extra:
        overrides.update(extra)
    env = ws.env(overrides)
    assert env["APPDATA"] == str(ws.app_data_dir)
    return env


def _seed_synthetic_suite(
    ws: TempWorkspace,
    suite_dir: Path,
    critic_path: Path,
    seed: int = 20261129,
) -> None:
    """Create a tiny valid CPU-runnable MultiLoRAGPT + critic suite inside `ws`."""
    tools_dir = str((ws.repo_root / "tools").resolve())
    exp_multicast = str((ws.repo_root / "experiments" / "multicast").resolve())
    exp_autoloop = str((ws.repo_root / "experiments" / "autoloop").resolve())
    for p in (tools_dir, exp_multicast, exp_autoloop):
        if p not in sys.path:
            sys.path.insert(0, p)

    import torch  # type: ignore[import-not-found]
    from v3.failure_ml import InteractionCriticNet, _save_critic_checkpoint  # type: ignore[import-not-found]
    from v3.lm import GIVEN, SPECIAL, build_comp_tables  # type: ignore[import-not-found]
    from v3.lora_lm import MultiLoRAGPT  # type: ignore[import-not-found]

    torch.manual_seed(seed)

    scene_tags = [
        "blue eyes",
        "silver hair",
        "school uniform",
        "classroom",
        "smile",
        "standing",
        "looking at viewer",
        "indoors",
        "day",
        "long hair",
    ]
    tags_dir = ws.app_data_dir / "com.kill9.comfyview" / "tags"
    tags_dir.mkdir(parents=True, exist_ok=True)
    (tags_dir / "danbooru.csv").write_text(
        "\n".join(f"{t.replace(' ', '_')},0,10000," for t in ["1girl", "1boy", "solo", *scene_tags]) + "\n",
        encoding="utf-8",
    )
    vocab = SPECIAL + GIVEN + scene_tags
    corpus = [
        {
            "cast": "solo",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "school uniform", "smile", "classroom"],
            "steps": [0, 0, 4, 7, 2],
            "split": "ts",
        },
        {
            "cast": "solo",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "long hair", "standing", "indoors", "day"],
            "steps": [0, 0, 0, 5, 2, 2],
            "split": "keep",
        },
        {
            "cast": "pair",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "school uniform", "looking at viewer", "classroom"],
            "steps": [0, 0, 4, 6, 2],
            "split": "keep",
        },
        {
            "cast": "pair",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "standing", "smile", "indoors"],
            "steps": [0, 0, 5, 7, 2],
            "split": "ts",
        },
    ]
    comp_meta = build_comp_tables(vocab, corpus)

    suite_dir.mkdir(parents=True, exist_ok=True)
    corpus_payload = {
        "vocab": vocab,
        "comp_meta": comp_meta,
        "corpus": corpus,
    }
    (suite_dir / "corpus.json").write_text(
        json.dumps(corpus_payload, ensure_ascii=False), encoding="utf-8"
    )

    net = MultiLoRAGPT(len(vocab), comp_meta)
    torch.save(
        {
            "model": net.state_dict(),
            "vocab": vocab,
            "comp_meta": comp_meta,
            "retrained": {"at": "2026-11-29 12:00"},
        },
        suite_dir / "best.pt",
    )
    for sp in ("ts", "keep", "fail"):
        torch.save(net.loras[sp].state_dict(), suite_dir / f"lora_{sp}.pt")

    policy = {
        "exploit": {
            "w_ts": 0.3,
            "w_keep": 0.7,
            "w_fail": 0.6,
            "w_ml_step": 0.8,
            "novel_bonus": 1.4,
        },
        "explore_arms": {
            "explore_ts": {
                "w_ts": 0.7,
                "w_keep": 0.3,
                "w_fail": 0.6,
                "w_ml_step": 0.8,
                "novel_bonus": 1.8,
            }
        },
        "arm_stats": {"exploit": {"n": 1, "k": 1}, "explore_ts": {"n": 1, "k": 0}},
    }
    (suite_dir / "policy.json").write_text(
        json.dumps(policy, ensure_ascii=False), encoding="utf-8"
    )

    critic_vocab = ["<pad>"] + scene_tags
    critic_meta = build_comp_tables(critic_vocab)
    critic_net = InteractionCriticNet(len(critic_vocab), critic_meta)
    _save_critic_checkpoint(
        critic_net,
        critic_vocab,
        critic_meta,
        {},
        n_rows=4,
        out_path=str(critic_path),
        trained_rounds={"r8"},
        oos_metrics={"trash_auc": 0.75, "keep_auc": 0.75},
    )


def _start_mock_comfyui(port: int) -> tuple[http.server.ThreadingHTTPServer, list[dict[str, Any]], threading.Thread]:
    recorded_prompts: list[dict[str, Any]] = []
    lock = threading.Lock()

    class MockComfyHandler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path == "/queue":
                body = json.dumps(
                    {
                        "queue_running": [["run-1", {}]],
                        "queue_pending": [["pend-1", {}], ["pend-2", {}]],
                    }
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_response(404)
            self.end_headers()

        def do_POST(self) -> None:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length)
            if self.path == "/prompt":
                payload = json.loads(raw.decode("utf-8"))
                with lock:
                    idx = len(recorded_prompts) + 1
                    recorded_prompts.append(payload)
                resp = json.dumps({"prompt_id": f"mock-pid-{idx}"}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(resp)))
                self.end_headers()
                self.wfile.write(resp)
                return
            self.send_response(404)
            self.end_headers()

        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            return

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), MockComfyHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, recorded_prompts, thread


@e2e_test(tier=1, area="FA7")
class TestFa7AiComposerMl(unittest.TestCase):
    """Happy-path E2E coverage for AI Composer resident worker, ComfyUI HTTP, and retrain/rollback."""

    def test_t1_fa7_01_resident_ml_worker_health_and_produce_range(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert py_info.path is not None and worker_info.path is not None

        with TempWorkspace() as ws:
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            env = _v3_env(ws, reg, {"COMFYVIEW_FAILURE_ML_PATH": str(critic_path)})
            with JsonRpcClient(
                [py_info.path, "-X", "utf8", "-u", worker_info.path],
                cwd=ws.repo_root,
                env=env,
                tracker=ws.tracker,
            ) as client:
                p1 = client.call("ping", timeout=30.0)
                self.assertIsInstance(p1, dict)
                self.assertTrue(p1.get("ok"))
                pid1 = int(p1["pid"])
                self.assertGreater(pid1, 0)

                st0 = client.call("status", timeout=15.0)
                self.assertIsInstance(st0, dict)
                self.assertTrue(st0.get("ok"))
                self.assertFalse(st0.get("busy"))
                self.assertEqual(st0.get("loaded"), [])

                common_params = {
                    "suite_dir": str(suite_dir),
                    "critic_path": str(critic_path),
                    "device": "cpu",
                    "no_qwen_reranker": True,
                    "no_ledger": True,
                }

                res_min = client.call(
                    "produce",
                    {"count": 10, "pair_share": 0.5, "seed": 101, **common_params},
                    timeout=60.0,
                )
                prompts_min = res_min.get("prompts", res_min if isinstance(res_min, list) else [])
                self.assertEqual(len(prompts_min), 10)
                self.assertTrue(all(isinstance(p, str) and p.strip() for p in prompts_min))

                st1 = client.call("status", timeout=15.0)
                self.assertTrue(st1.get("ok"))
                self.assertTrue(st1.get("loaded"), f"Expected non-empty loaded list after produce: {st1!r}")

                res_max = client.call(
                    "produce",
                    {"count": 2000, "pair_share": 0.5, "seed": 202, **common_params},
                    timeout=180.0,
                )
                prompts_max = res_max.get("prompts", res_max if isinstance(res_max, list) else [])
                self.assertEqual(len(prompts_max), 2000)

                uv = client.call("unload_vram", timeout=30.0)
                self.assertTrue(uv.get("unloaded"))
                st2 = client.call("status", timeout=15.0)
                self.assertEqual(st2.get("loaded"), [])

                p2 = client.call("ping", timeout=15.0)
                self.assertEqual(int(p2["pid"]), pid1, "Resident worker PID must stay identical")

    def test_t1_fa7_02_workshop_filter_subtraction_of_exceptions(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert py_info.path is not None and worker_info.path is not None

        remove_tags = [str(t) for t in WORKSHOP_RULES["removeTags"]]  # type: ignore[index]
        exempt_tags = set(str(t) for t in WORKSHOP_RULES["exemptTags"])  # type: ignore[index]
        effective_ban = [t for t in remove_tags if t not in exempt_tags]
        self.assertEqual(effective_ban, ["masterpiece", "highres"])
        self.assertNotIn("best quality", effective_ban)

        with TempWorkspace() as ws:
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            env = _v3_env(ws, reg, {"COMFYVIEW_FAILURE_ML_PATH": str(critic_path)})
            with JsonRpcClient(
                [py_info.path, "-X", "utf8", "-u", worker_info.path],
                cwd=ws.repo_root,
                env=env,
                tracker=ws.tracker,
            ) as client:
                p1 = client.call("ping", timeout=30.0)
                self.assertTrue(p1.get("ok"))
                pid1 = int(p1["pid"])
                self.assertGreater(pid1, 0)

                common_params = {
                    "suite_dir": str(suite_dir),
                    "critic_path": str(critic_path),
                    "device": "cpu",
                    "no_qwen_reranker": True,
                    "no_ledger": True,
                }
                res = client.call(
                    "produce",
                    {
                        "count": 10,
                        "pair_share": 0.0,
                        "must": ["smile"],
                        "ban": effective_ban + ["school uniform"],
                        "seed": 303,
                        **common_params,
                    },
                    timeout=60.0,
                )
                prompts = res.get("prompts", res if isinstance(res, list) else [])
                self.assertEqual(len(prompts), 10)
                for p in prompts:
                    tags = [t.strip().lower() for t in p.split(",")]
                    self.assertNotIn("school uniform", tags)
                    self.assertNotIn("masterpiece", tags)
                    self.assertNotIn("highres", tags)

                # Verify excepted tag is NOT banned when passed in must
                res_exc = client.call(
                    "produce",
                    {
                        "count": 10,
                        "pair_share": 0.0,
                        "must": ["blue eyes"],
                        "ban": effective_ban,
                        "seed": 304,
                        **common_params,
                    },
                    timeout=60.0,
                )
                prompts_exc = res_exc.get("prompts", res_exc if isinstance(res_exc, list) else [])
                self.assertTrue(
                    all("blue eyes" in [t.strip().lower() for t in p.split(",")] for p in prompts_exc),
                    f"Expected non-banned tag preserved: {prompts_exc[:2]}",
                )
                p2 = client.call("ping", timeout=15.0)
                self.assertEqual(int(p2["pid"]), pid1)

    def test_t1_fa7_03_comfyui_status_and_send_http_client(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        reg.require("v3-comfy-send")
        assert py_info.path is not None

        port = alloc_port()
        server, recorded, _ = _start_mock_comfyui(port)
        base_url = f"http://127.0.0.1:{port}"
        try:
            with TempWorkspace() as ws:
                env = _v3_env(ws, reg)
                st_proc = subprocess.run(
                    [str(py_info.path), "-X", "utf8", "-m", "v3.comfy_send", "status", "--url", base_url, "--json"],
                    cwd=str(ws.repo_root),
                    env=env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=20,
                    check=False,
                )
                self.assertEqual(st_proc.returncode, 0, st_proc.stderr)
                st_json = json.loads(st_proc.stdout)
                self.assertTrue(st_json["reachable"])
                self.assertEqual(st_json["running"], 1)
                self.assertEqual(st_json["pending"], 2)

                template_path = ws.temp_dir / "template_api.json"
                template = {
                    "94": {
                        "class_type": "TextQueueLine",
                        "inputs": {"text": "old line 1\nold line 2", "index": 1},
                    },
                    "55": {
                        "class_type": "RuleBasedPromptModifier",
                        "inputs": {"original_prompt": ["6", 0]},
                    },
                    "6": {
                        "class_type": "CLIPTextEncode",
                        "inputs": {"text": "placeholder", "clip": ["4", 1]},
                    },
                    "7": {
                        "class_type": "CLIPTextEncode",
                        "inputs": {"text": "lowres", "clip": ["4", 1]},
                    },
                    "5": {
                        "class_type": "EmptyLatentImage",
                        "inputs": {"width": 512, "height": 512, "batch_size": 1},
                    },
                    "3": {
                        "class_type": "KSampler",
                        "inputs": {
                            "seed": 1,
                            "steps": 20,
                            "cfg": 7.0,
                            "positive": ["55", 0],
                            "negative": ["7", 0],
                            "latent_image": ["5", 0],
                        },
                    },
                    "9": {
                        "class_type": "SaveImage",
                        "inputs": {"filename_prefix": "ComfyUI", "images": ["3", 0]},
                    },
                }
                template_path.write_text(json.dumps(template), encoding="utf-8")

                prompts_file = ws.temp_dir / "prompts.txt"
                prompts_file.write_text(
                    "1girl, yuuka (blue archive), silver hair\n1boy, knight, starry sky\n",
                    encoding="utf-8",
                )

                sd_proc = subprocess.run(
                    [
                        str(py_info.path),
                        "-X",
                        "utf8",
                        "-m",
                        "v3.comfy_send",
                        "send",
                        "--prompts-file",
                        str(prompts_file),
                        "--url",
                        base_url,
                        "--template",
                        str(template_path),
                        "--subfolder",
                        "auto screening/v3auto/{date}",
                        "--width",
                        "896",
                        "--height",
                        "1152",
                        "--seed",
                        "42",
                        "--json",
                        "--json-progress",
                    ],
                    cwd=str(ws.repo_root),
                    env=env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(sd_proc.returncode, 0, sd_proc.stderr)
                self.assertIn("PROGRESS 50.0", sd_proc.stderr)
                self.assertIn("PROGRESS 100.0", sd_proc.stderr)

                sd_json = json.loads(sd_proc.stdout)
                self.assertEqual(sd_json["queued"], 2)
                self.assertEqual(sd_json["failed"], 0)
                self.assertEqual(sd_json["total"], 2)
                self.assertEqual(len(recorded), 2)

                g0 = recorded[0]["prompt"]
                self.assertNotIn("94", g0, "TextQueueLine must be removed")
                self.assertNotIn("55", g0, "RuleBasedPromptModifier must be bypassed/removed")
                self.assertEqual(g0["3"]["inputs"]["positive"], ["6", 0])
                self.assertEqual(g0["6"]["inputs"]["text"], r"1girl, yuuka \(blue archive\), silver hair")
                self.assertEqual(g0["5"]["inputs"]["width"], 896)
                self.assertEqual(g0["5"]["inputs"]["height"], 1152)
        finally:
            server.shutdown()
            server.server_close()

    def test_t1_fa7_04_retrain_folders_mark_scan_and_verify_staged_pass(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        reg.require("v3-lora-retrain")
        assert py_info.path is not None

        with TempWorkspace() as ws:
            v3_dir = _v3_data_dir(ws)
            suite_dir = v3_dir / "lm_lora_suite"
            staged_dir = v3_dir / "lm_lora_suite_next"
            cur_critic = ws.app_data_dir / "cur_critic.pt"
            stg_critic = ws.app_data_dir / "stg_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, cur_critic)
            shutil.copytree(suite_dir, staged_dir)
            shutil.copy2(cur_critic, stg_critic)

            # Seed isolated requests_*.jsonl so `scan` stays strictly inside ws.app_data_dir
            req_dir = ws.app_data_dir / "com.kill9.comfyview" / "preference-lab" / "solo"
            req_dir.mkdir(parents=True, exist_ok=True)
            (req_dir / "requests_2026-10-15.jsonl").write_text("", encoding="utf-8")

            # Seed sorted folder with _Keep / _Trash / root PNGs
            batch_dir = ws.output_dir / "batch_sorted_01"
            (batch_dir / "_Keep").mkdir(parents=True, exist_ok=True)
            (batch_dir / "_Trash").mkdir(parents=True, exist_ok=True)
            (batch_dir / "_Keep" / "k1.png").write_bytes(make_png(16, 16))
            (batch_dir / "_Trash" / "t1.png").write_bytes(make_png(16, 16))
            (batch_dir / "p1.png").write_bytes(make_png(16, 16))

            env = _v3_env(ws, reg)

            f_proc = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-m", "v3.lora_retrain", "folders", "--json"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(f_proc.returncode, 0, f_proc.stderr)
            f_json = json.loads(f_proc.stdout)
            for key in ("active_model", "snapshots", "policy", "folders", "history"):
                self.assertIn(key, f_json)

            # Mark --done and verify DB + JSON response, then --undone
            m_done = subprocess.run(
                [
                    str(py_info.path),
                    "-X",
                    "utf8",
                    "-m",
                    "v3.lora_retrain",
                    "mark",
                    "--folder",
                    str(batch_dir),
                    "--done",
                    "--json",
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(m_done.returncode, 0, m_done.stderr)
            done_res = json.loads(m_done.stdout)
            self.assertTrue(done_res["done"])
            self.assertEqual(done_res["n_keep"], 1)
            self.assertEqual(done_res["n_trash"], 1)
            self.assertEqual(done_res["n_root"], 1)

            db_path = v3_dir / "v3.sqlite"
            con = sqlite3.connect(str(db_path))
            try:
                cnt = con.execute("SELECT COUNT(*) FROM sorted_folder").fetchone()[0]
                self.assertEqual(cnt, 1)
            finally:
                con.close()

            m_undone = subprocess.run(
                [
                    str(py_info.path),
                    "-X",
                    "utf8",
                    "-m",
                    "v3.lora_retrain",
                    "mark",
                    "--folder",
                    str(batch_dir),
                    "--undone",
                    "--json",
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(m_undone.returncode, 0, m_undone.stderr)
            self.assertFalse(json.loads(m_undone.stdout)["done"])

            # Verify scan CLI executes cleanly on isolated corpus
            s_proc = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-m", "v3.lora_retrain", "scan", "--no-near-copies", "--json"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=60,
                check=False,
            )
            self.assertEqual(s_proc.returncode, 0, s_proc.stderr)
            scan_json = json.loads(s_proc.stdout)
            self.assertIn("policy", scan_json)
            self.assertIn("checked_folders", scan_json)

            # Verify offline safety gate passes for healthy metrics in isolated subprocess
            gate_code = (
                "import json, sys; "
                "from v3.lora_retrain import verify_staged; "
                "ok, reasons, sim = verify_staged("
                "sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], "
                "{'keep_nll': {'old': 2.2, 'new': 2.1}, 'dpo': {'skipped': False, 'pref_acc': 0.65}, "
                "'critic': {'old_trash_auc': 0.75, 'new_trash_auc': 0.76, 'old_keep_auc': 0.74, 'new_keep_auc': 0.75}}, "
                "device='cpu', sim_n=4, seed=20261129); "
                "print(json.dumps({'ok': ok, 'reasons': reasons, 'sim': sim}))"
            )
            g_proc = subprocess.run(
                [
                    str(py_info.path),
                    "-X",
                    "utf8",
                    "-c",
                    gate_code,
                    str(suite_dir),
                    str(staged_dir),
                    str(cur_critic),
                    str(stg_critic),
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=60,
                check=False,
            )
            self.assertEqual(g_proc.returncode, 0, g_proc.stderr)
            g_json = json.loads(g_proc.stdout)
            self.assertTrue(g_json["ok"], f"Expected safety gate pass, got reasons={g_json['reasons']}")
            self.assertEqual(g_json["reasons"], [])

    def test_t1_fa7_05_retrain_snapshot_list_and_atomic_rollback(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        reg.require("v3-lora-retrain")
        assert py_info.path is not None

        with TempWorkspace() as ws:
            v3_dir = _v3_data_dir(ws)
            suite_dir = v3_dir / "lm_lora_suite"
            suite_dir.mkdir(parents=True, exist_ok=True)
            snap_name = "prev_20261129_120000"
            snap_dir = suite_dir / snap_name
            snap_dir.mkdir(parents=True, exist_ok=True)

            active_files = {
                "corpus.json": b'{"version": "active"}',
                "best.pt": b"ACTIVE_BEST_WEIGHTS",
                "lora_ts.pt": b"ACTIVE_TS",
                "lora_keep.pt": b"ACTIVE_KEEP",
                "lora_fail.pt": b"ACTIVE_FAIL",
                "policy.json": b'{"exploit": {"w_ts": 0.9}}',
            }
            snap_files = {
                "corpus.json": b'{"version": "snapshot"}',
                "best.pt": b"SNAPSHOT_BEST_WEIGHTS",
                "lora_ts.pt": b"SNAP_TS",
                "lora_keep.pt": b"SNAP_KEEP",
                "lora_fail.pt": b"SNAP_FAIL",
                "policy.json": b'{"exploit": {"w_ts": 0.3}}',
            }
            for fname, data in active_files.items():
                (suite_dir / fname).write_bytes(data)
            for fname, data in snap_files.items():
                (snap_dir / fname).write_bytes(data)

            env = _v3_env(ws, reg)

            f_proc = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-m", "v3.lora_retrain", "folders", "--json"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(f_proc.returncode, 0, f_proc.stderr)
            f_json = json.loads(f_proc.stdout)
            snap_names = [s["name"] for s in f_json["snapshots"]]
            self.assertIn(snap_name, snap_names)

            rb_proc = subprocess.run(
                [
                    str(py_info.path),
                    "-X",
                    "utf8",
                    "-m",
                    "v3.lora_retrain",
                    "rollback",
                    "--snapshot",
                    snap_name,
                    "--json",
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(rb_proc.returncode, 0, rb_proc.stderr)
            rb_json = json.loads(rb_proc.stdout)
            self.assertEqual(rb_json["status"], "rolled_back")
            self.assertEqual(rb_json["restored"], snap_name)
            self.assertTrue(str(rb_json["backup"]).startswith("prev_before_rollback_"))

            for fname, expected in snap_files.items():
                self.assertEqual((suite_dir / fname).read_bytes(), expected, fname)
            backup_dir = suite_dir / rb_json["backup"]
            self.assertTrue(backup_dir.is_dir())
            for fname, old_bytes in active_files.items():
                self.assertEqual((backup_dir / fname).read_bytes(), old_bytes, fname)

            tmp_leftovers = [p.name for p in suite_dir.iterdir() if p.name.endswith(".tmp")]
            self.assertEqual(tmp_leftovers, [], f"Found .tmp leftovers: {tmp_leftovers}")

            con = sqlite3.connect(str(v3_dir / "v3.sqlite"))
            try:
                rows = con.execute(
                    "SELECT status, snapshot_dir FROM retrain_history WHERE status = 'rollback'"
                ).fetchall()
                self.assertEqual(len(rows), 1)
                self.assertEqual(rows[0][1], rb_json["backup"])
            finally:
                con.close()

            # Also verify atomic critic + reranker rollback in isolated ws paths
            ws_critic = ws.app_data_dir / "isolated_kb" / "failure_ml.pt"
            ws_reranker = ws.app_data_dir / "isolated_kb" / "qwen_reranker.pt"
            ws_critic.parent.mkdir(parents=True, exist_ok=True)
            ws_critic.write_bytes(b"ACTIVE_CRITIC")
            ws_reranker.write_bytes(b"ACTIVE_RERANKER")
            snap2 = suite_dir / "prev_20261129_120500"
            snap2.mkdir(parents=True, exist_ok=True)
            for fname, data in snap_files.items():
                (snap2 / fname).write_bytes(data)
            (snap2 / "failure_ml.pt").write_bytes(b"SNAP_CRITIC")
            (snap2 / "qwen_reranker.pt").write_bytes(b"SNAP_RERANKER")

            rb_py = (
                "import json, sys; "
                "from v3.lora_retrain import rollback_snapshot; "
                "from v3.store import connect; "
                "res = rollback_snapshot(sys.argv[1], suite_dir=sys.argv[2], "
                "critic_path=sys.argv[3], reranker_path=sys.argv[4], con=connect()); "
                "print(json.dumps(res))"
            )
            rb2 = subprocess.run(
                [
                    str(py_info.path),
                    "-X",
                    "utf8",
                    "-c",
                    rb_py,
                    "prev_20261129_120500",
                    str(suite_dir),
                    str(ws_critic),
                    str(ws_reranker),
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
                check=False,
            )
            self.assertEqual(rb2.returncode, 0, rb2.stderr)
            self.assertEqual(ws_critic.read_bytes(), b"SNAP_CRITIC")
            self.assertEqual(ws_reranker.read_bytes(), b"SNAP_RERANKER")
            self.assertEqual(
                [p.name for p in ws_critic.parent.iterdir() if p.name.endswith(".tmp")],
                [],
            )

    def test_t1_fa7_06_v3_store_appdata_wal_isolation_and_prompt_engine_crate(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        reg.require("v3-produce")
        cargo_info = reg.require("cargo")
        reg.require("prompt-engine")
        assert py_info.path is not None and cargo_info.path is not None

        real_appdata = os.environ.get("APPDATA", "")
        real_v3_db = (
            Path(real_appdata) / "com.kill9.comfyview" / "preference-lab" / "v3" / "v3.sqlite"
            if real_appdata
            else None
        )
        before_mtime = real_v3_db.stat().st_mtime if real_v3_db and real_v3_db.exists() else None

        with TempWorkspace() as ws:
            env = _v3_env(ws, reg)
            proc = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-m", "v3.jobs", "status"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=20,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

            iso_db = _v3_data_dir(ws) / "v3.sqlite"
            self.assertTrue(iso_db.is_file(), f"Expected isolated v3.sqlite at {iso_db}")
            con = sqlite3.connect(str(iso_db))
            try:
                mode = str(con.execute("PRAGMA journal_mode").fetchone()[0]).lower()
                self.assertEqual(mode, "wal")
                tables = {
                    r[0]
                    for r in con.execute(
                        "SELECT name FROM sqlite_master WHERE type='table'"
                    ).fetchall()
                }
                expected_tables = {
                    "prompt",
                    "render",
                    "tagger",
                    "label",
                    "job",
                    "generated_prompt",
                    "sorted_folder",
                    "retrain_history",
                }
                self.assertTrue(expected_tables.issubset(tables), f"Missing tables: {expected_tables - tables}")
            finally:
                con.close()

            if before_mtime is not None and real_v3_db is not None:
                self.assertEqual(real_v3_db.stat().st_mtime, before_mtime)

            cargo_target = os.environ.get("COMFYVIEW_E2E_CARGO_TARGET_DIR", "").strip() or str(
                reg.repo_root / "target_test_e2e"
            )
            cargo_env = ws.cargo_env({"CARGO_TARGET_DIR": cargo_target})
            cargo_proc = subprocess.run(
                [str(cargo_info.path), "test", "-p", "prompt-engine", "--lib"],
                cwd=str(ws.repo_root),
                env=cargo_env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=300,
                check=False,
            )
            self.assertEqual(
                cargo_proc.returncode,
                0,
                f"cargo test -p prompt-engine --lib failed:\n{cargo_proc.stdout}\n{cargo_proc.stderr}",
            )
            self.assertIn("test result: ok", cargo_proc.stdout)

    def test_t1_fa7_07_readonly_install_isolation_arbitrary_cwd_and_cuda_fallback(self) -> None:
        import hashlib
        import stat

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace() as ws:
            install_ro = ws.root / "install_ro"
            ro_tools = install_ro / "tools"
            ro_exp = install_ro / "experiments"
            unrelated_cwd = ws.root / "unrelated_cwd"
            unrelated_cwd.mkdir(parents=True, exist_ok=True)

            ignore_pyc = shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo", "poc")
            shutil.copytree(ws.repo_root / "tools" / "v3", ro_tools / "v3", ignore=ignore_pyc)
            for sub in ("multicast", "autoloop", "py"):
                src_sub = ws.repo_root / "experiments" / sub
                if src_sub.is_dir():
                    shutil.copytree(src_sub, ro_exp / sub, ignore=ignore_pyc)

            # Seed synthetic suite in isolated APPDATA with a guaranteed-uncached tag so `--lexicon` runs
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)
            uncached_tag = "brand_new_e2e_cloak_tag_99"
            corpus_path = suite_dir / "corpus.json"
            corpus_data = json.loads(corpus_path.read_text(encoding="utf-8"))
            if uncached_tag not in corpus_data["vocab"]:
                import torch  # type: ignore[import-not-found]
                from v3.lm import build_comp_tables  # type: ignore[import-not-found]
                from v3.lora_lm import MultiLoRAGPT  # type: ignore[import-not-found]

                corpus_data["vocab"].append(uncached_tag)
                corpus_data["comp_meta"] = build_comp_tables(corpus_data["vocab"], corpus_data["corpus"])
                corpus_path.write_text(json.dumps(corpus_data, ensure_ascii=False), encoding="utf-8")
                net = MultiLoRAGPT(len(corpus_data["vocab"]), corpus_data["comp_meta"])
                torch.save(
                    {
                        "model": net.state_dict(),
                        "vocab": corpus_data["vocab"],
                        "comp_meta": corpus_data["comp_meta"],
                        "retrained": {"at": "2026-11-29 12:00"},
                    },
                    suite_dir / "best.pt",
                )

            components_seed = ro_exp / "multicast" / "components.json"
            components_before_sha = hashlib.sha256(components_seed.read_bytes()).hexdigest()

            def _snapshot_tree(root: Path) -> dict[str, tuple[int, int]]:
                snap: dict[str, tuple[int, int]] = {}
                for dirpath, _, filenames in os.walk(root):
                    for fn in filenames:
                        p = Path(dirpath) / fn
                        st = p.stat()
                        snap[p.relative_to(root).as_posix()] = (st.st_size, st.st_mtime_ns)
                return snap

            # Mark all files inside install_ro read-only before snapshot
            for dirpath, _, filenames in os.walk(install_ro):
                for fn in filenames:
                    os.chmod(Path(dirpath) / fn, stat.S_IREAD)
            before_snap = _snapshot_tree(install_ro)

            try:
                sanitized_pp = os.pathsep.join(
                    str(p)
                    for p in (
                        ro_tools,
                        ro_exp / "multicast",
                        ro_exp / "autoloop",
                        ro_exp / "py",
                    )
                    if p.is_dir()
                )
                iso_env = ws.env(
                    {
                        "PYTHONNOUSERSITE": "1",
                        "PYTHONDONTWRITEBYTECODE": "1",
                        "PYTHONUTF8": "1",
                        "PYTHONPATH": sanitized_pp,
                        "COMFYVIEW_TOOLS_DIR": str(ro_tools),
                        "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                        "COMFYVIEW_APP_DATA_DIR": str(ws.app_data_dir / "com.kill9.comfyview"),
                        "COMFYVIEW_V3_DATA": str(_v3_data_dir(ws)),
                        "COMFYVIEW_FAILURE_ML_PATH": str(critic_path),
                        "COMFYVIEW_READONLY_CACHE": "0",
                    }
                )

                # 1) Launch resident worker from arbitrary CWD against read-only script tree with scipy/sklearn blocked
                block_bootstrap = (
                    "import sys; "
                    "sys.modules['scipy'] = None; sys.modules['scipy.sparse'] = None; "
                    "sys.modules['sklearn'] = None; sys.modules['sklearn.metrics'] = None; "
                    "from v3 import ml_worker; ml_worker.main(['--idle-unload-secs', '0'])"
                )
                with JsonRpcClient(
                    [py_info.path, "-B", "-X", "utf8", "-u", "-W", "ignore", "-c", block_bootstrap],
                    cwd=unrelated_cwd,
                    env=iso_env,
                    tracker=ws.tracker,
                ) as client:
                    res = client.call(
                        "produce",
                        {
                            "count": 3,
                            "pair_share": 0.5,
                            "seed": 77,
                            "suite_dir": str(suite_dir),
                            "critic_path": str(critic_path),
                            "device": "cpu",
                            "no_qwen_reranker": True,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(res["prompts"]), 3)

                # Verify ZERO writes, ZERO .pyc, and untouched bundled components.json inside install_ro
                after_snap = _snapshot_tree(install_ro)
                self.assertEqual(after_snap, before_snap, "Read-only install tree was mutated!")
                self.assertEqual(
                    hashlib.sha256(components_seed.read_bytes()).hexdigest(),
                    components_before_sha,
                )
                self.assertEqual(list(install_ro.rglob("*.pyc")), [])
                self.assertEqual(list(install_ro.rglob("__pycache__")), [])

                # Verify newly classified lexicon tag was persisted ONLY to %APPDATA% overlay
                overlay_file = _v3_data_dir(ws) / "lexicon_components.json"
                self.assertTrue(overlay_file.is_file(), f"Expected lexicon overlay at {overlay_file}")
                overlay_data = json.loads(overlay_file.read_text(encoding="utf-8"))
                self.assertIn(uncached_tag, overlay_data)

                # 2) Simulated CUDA initialization RuntimeError under device="auto" -> transparent CPU fallback
                cuda_fail_bootstrap = "\n".join(
                    [
                        "import torch",
                        "from v3 import ml_worker, lora_lm, qwen_reranker",
                        "torch.cuda.is_available = lambda: True",
                        "torch.cuda.is_bf16_supported = lambda: False",
                        "qwen_reranker.comfy_is_busy = lambda *a, **kw: False",
                        "_orig_to = lora_lm.MultiLoRAGPT.to",
                        "def _boom_cuda(self, *a, **kw):",
                        "    dev = kw.get('device', a[0] if a else None)",
                        "    if str(dev).startswith('cuda'):",
                        "        raise RuntimeError('CUDA driver version is insufficient for CUDA runtime version')",
                        "    return _orig_to(self, *a, **kw)",
                        "lora_lm.MultiLoRAGPT.to = _boom_cuda",
                        "ml_worker.main(['--idle-unload-secs', '0'])",
                    ]
                )
                with JsonRpcClient(
                    [py_info.path, "-B", "-X", "utf8", "-u", "-W", "ignore", "-c", cuda_fail_bootstrap],
                    cwd=unrelated_cwd,
                    env=iso_env,
                    tracker=ws.tracker,
                ) as client:
                    fb_res = client.call(
                        "produce",
                        {
                            "count": 2,
                            "pair_share": 0.5,
                            "seed": 88,
                            "suite_dir": str(suite_dir),
                            "critic_path": str(critic_path),
                            "device": "auto",
                            "no_qwen_reranker": True,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(fb_res["prompts"]), 2)
                    self.assertEqual(fb_res["device"], "cpu (CUDA driver fallback)")
                    st = client.call("status", timeout=15.0)
                    self.assertIn(
                        "CUDA driver version is insufficient",
                        str((st.get("cuda") or {}).get("fallback_reason") or ""),
                    )
                    # Explicit device="cuda" must still return a JSON-RPC error
                    with self.assertRaises(Exception):
                        client.call(
                            "produce",
                            {
                                "count": 1,
                                "suite_dir": str(suite_dir),
                                "critic_path": str(critic_path),
                                "device": "cuda",
                                "no_qwen_reranker": True,
                                "no_ledger": True,
                            },
                            timeout=30.0,
                        )
            finally:
                for dirpath, _, filenames in os.walk(install_ro):
                    for fn in filenames:
                        try:
                            os.chmod(Path(dirpath) / fn, stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_t1_fa7_09_taste_free_base_cold_start_and_readonly_suite(self) -> None:
        import stat

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace() as ws:
            pack_ro = ws.root / "pack_ro"
            ro_tags = pack_ro / "tags"
            ro_base = pack_ro / "base_suite"
            unrelated_cwd = ws.root / "unrelated_cwd"
            ro_tags.mkdir(parents=True, exist_ok=True)
            unrelated_cwd.mkdir(parents=True, exist_ok=True)

            bundled_csv = ro_tags / "danbooru.csv"
            bundled_csv.write_text(
                "\n".join(
                    [
                        "1girl,0,6000000,",
                        "1boy,0,2000000,",
                        "solo,0,5000000,",
                        "hetero,0,1000000,",
                        "blue_eyes,0,500000,",
                        "silver_hair,0,400000,",
                        "long_hair,0,800000,",
                        "smile,0,700000,",
                        "school_uniform,0,600000,",
                        "classroom,0,300000,",
                        "outdoors,0,500000,",
                        "standing,0,500000,",
                        "indoors,0,500000,",
                        "looking_at_viewer,0,700000,",
                        "dress,0,600000,",
                        "skirt,0,600000,",
                        "hat,0,200000,",
                        "beard,0,50000,",
                        "pubic_hair,0,100000,",
                        "bad_anatomy,0,10000,",
                        "yuuka_(blue_archive),4,20000,",
                        "blue_archive,3,300000,",
                    ]
                )
                + "\n",
                encoding="utf-8",
            )

            pool_file = ws.root / "synthetic_danbooru_pool.jsonl"
            pool_lines = []
            for i in range(10):
                pool_lines.append(
                    json.dumps(
                        {
                            "id": 1000 + i,
                            "score": 100 - i,
                            "rating": "g",
                            "general": [
                                "1girl",
                                "solo",
                                "silver_hair",
                                "blue_eyes",
                                "long_hair",
                                "smile",
                                "school_uniform",
                                "classroom",
                                "outdoors",
                                "standing",
                                "hat",
                                "dress",
                                "bad_anatomy",
                                "yuuka_(blue_archive)",
                                "blue_archive",
                            ],
                        }
                    )
                )
                pool_lines.append(
                    json.dumps(
                        {
                            "id": 2000 + i,
                            "score": 90 - i,
                            "rating": "g",
                            "general": [
                                "1girl",
                                "1boy",
                                "hetero",
                                "silver_hair",
                                "blue_eyes",
                                "beard",
                                "standing",
                                "indoors",
                                "looking_at_viewer",
                                "smile",
                                "skirt",
                                "outdoors",
                            ],
                        }
                    )
                )
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            build_env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                    "COMFYVIEW_APP_DATA_DIR": str(ws.app_data_dir / "com.kill9.comfyview"),
                    "COMFYVIEW_V3_DATA": str(_v3_data_dir(ws)),
                    "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                },
            )
            build_proc = subprocess.run(
                [
                    str(py_info.path),
                    "-B",
                    "-X",
                    "utf8",
                    "-m",
                    "v3.base_suite",
                    "build",
                    "--out",
                    str(ro_base),
                    "--pool",
                    str(pool_file),
                    "--danbooru-csv",
                    str(bundled_csv),
                    "--device",
                    "cpu",
                    "--epochs",
                    "1",
                    "--dim",
                    "24",
                    "--layers",
                    "2",
                    "--heads",
                    "2",
                    "--rank",
                    "4",
                    "--min-tag",
                    "1",
                    "--min-danbooru",
                    "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(
                build_proc.returncode,
                0,
                f"v3.base_suite build failed:\nstdout={build_proc.stdout}\nstderr={build_proc.stderr}",
            )

            verify_proc = subprocess.run(
                [
                    str(py_info.path),
                    "-B",
                    "-X",
                    "utf8",
                    "-m",
                    "v3.base_suite",
                    "verify",
                    "--suite",
                    str(ro_base),
                    "--danbooru-csv",
                    str(bundled_csv),
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(
                verify_proc.returncode,
                0,
                f"v3.base_suite verify failed:\nstdout={verify_proc.stdout}\nstderr={verify_proc.stderr}",
            )

            # Wipe any transient app_data artifacts so cold-start begins with a genuinely empty %APPDATA%
            if ws.app_data_dir.exists():
                shutil.rmtree(ws.app_data_dir)
            ws.app_data_dir.mkdir(parents=True, exist_ok=True)

            def _snapshot_tree(root: Path) -> dict[str, tuple[int, int]]:
                snap: dict[str, tuple[int, int]] = {}
                for dirpath, _, filenames in os.walk(root):
                    for fn in filenames:
                        p = Path(dirpath) / fn
                        st = p.stat()
                        snap[p.relative_to(root).as_posix()] = (st.st_size, st.st_mtime_ns)
                return snap

            for dirpath, _, filenames in os.walk(pack_ro):
                for fn in filenames:
                    os.chmod(Path(dirpath) / fn, stat.S_IREAD)
            before_snap = _snapshot_tree(pack_ro)

            try:
                cold_env = _v3_env(
                    ws,
                    reg,
                    {
                        "PYTHONNOUSERSITE": "1",
                        "PYTHONDONTWRITEBYTECODE": "1",
                        "PYTHONUTF8": "1",
                        "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                        "COMFYVIEW_APP_DATA_DIR": str(ws.app_data_dir / "com.kill9.comfyview"),
                        "COMFYVIEW_V3_DATA": str(_v3_data_dir(ws)),
                        "COMFYVIEW_BASE_SUITE_DIR": str(ro_base),
                        "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                    },
                )
                with JsonRpcClient(
                    [py_info.path, "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                    cwd=unrelated_cwd,
                    env=cold_env,
                    tracker=ws.tracker,
                ) as client:
                    # 1) Offline solo cold-start (no suite_dir, no critic_path passed!)
                    res_solo = client.call(
                        "produce",
                        {
                            "count": 4,
                            "pair_share": 0.0,
                            "explore": 0.2,
                            "must": ["pubic hair"],
                            "device": "cpu",
                            "seed": 11,
                            "no_ledger": False,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(res_solo["count"], 4)
                    for prompt in res_solo["prompts"]:
                        tags = [t.strip() for t in prompt.split(",") if t.strip()]
                        self.assertGreater(len(tags), 4, f"Solo base prompt truncated: {prompt}")
                        self.assertIn("1girl", tags)
                        self.assertIn("solo", tags)
                        self.assertIn("pubic hair", tags, f"Subjective author dislike blocked pubic hair: {prompt}")
                        self.assertNotIn("yuuka (blue archive)", tags)
                        self.assertNotIn("blue archive", tags)

                    # 2) Offline pair cold-start: beard allowed, objective defect `bad anatomy` still blocked
                    res_pair = client.call(
                        "produce",
                        {
                            "count": 4,
                            "pair_share": 1.0,
                            "explore": 0.2,
                            "must": ["beard", "bad anatomy"],
                            "device": "cpu",
                            "seed": 22,
                            "no_ledger": False,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(res_pair["count"], 4)
                    for prompt in res_pair["prompts"]:
                        tags = [t.strip() for t in prompt.split(",") if t.strip()]
                        self.assertGreater(len(tags), 4, f"Pair base prompt truncated: {prompt}")
                        self.assertIn("1girl", tags)
                        self.assertIn("1boy", tags)
                        self.assertIn("beard", tags, f"Subjective author dislike blocked beard: {prompt}")
                        self.assertNotIn("bad anatomy", tags, f"Objective defect leaked: {prompt}")
                        self.assertNotIn("yuuka (blue archive)", tags)

                    # 3) Explicit user ban blocks subjective tags cleanly
                    res_banned = client.call(
                        "produce",
                        {
                            "count": 2,
                            "pair_share": 1.0,
                            "must": ["beard"],
                            "ban": ["beard"],
                            "device": "cpu",
                            "seed": 33,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    for prompt in res_banned["prompts"]:
                        tags = [t.strip() for t in prompt.split(",") if t.strip()]
                        self.assertNotIn("beard", tags)

                # Zero mutations inside read-only base_suite and bundled tags
                self.assertEqual(_snapshot_tree(pack_ro), before_snap, "Read-only pack_ro was mutated!")
                # Mutable state persisted strictly inside isolated %APPDATA%
                self.assertTrue((_v3_data_dir(ws) / "lora_produce_state.json").is_file())
                self.assertTrue((_v3_data_dir(ws) / "v3.sqlite").is_file())
                self.assertFalse((ws.app_data_dir / "com.kill9.comfyview" / "tags" / "danbooru.csv").exists())
            finally:
                for dirpath, _, filenames in os.walk(pack_ro):
                    for fn in filenames:
                        try:
                            os.chmod(Path(dirpath) / fn, stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_t1_fa7_10_cold_start_user_curation_retrain_and_tag_shift(self) -> None:
        import contextlib
        import random
        import stat

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace() as ws:
            pack_ro = ws.root / "pack_ro"
            ro_tags = pack_ro / "tags"
            ro_base = pack_ro / "base_suite"
            unrelated_cwd = ws.root / "unrelated_cwd"
            ro_tags.mkdir(parents=True, exist_ok=True)
            unrelated_cwd.mkdir(parents=True, exist_ok=True)

            all_tags = [
                "1girl", "1boy", "solo", "hetero",
                "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
                "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
                "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
                "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
                "rain", "dark", "umbrella", "crying", "alley", "shadow",
                "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
            ]
            bundled_csv = ro_tags / "danbooru.csv"
            bundled_csv.write_text(
                "\n".join(f"{t},0,500000," for t in all_tags) + "\n",
                encoding="utf-8",
            )

            rng = random.Random(2026)
            scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
            pool_lines = []
            for i in range(40):
                pool_lines.append(
                    json.dumps({
                        "id": 1000 + i,
                        "score": 100 - i,
                        "rating": "g",
                        "general": ["1girl", "solo"] + rng.sample(scene_pool, 10),
                    })
                )
                pool_lines.append(
                    json.dumps({
                        "id": 2000 + i,
                        "score": 90 - i,
                        "rating": "g",
                        "general": ["1girl", "1boy", "hetero"] + rng.sample(scene_pool, 10),
                    })
                )
            pool_file = ws.root / "cold_pool.jsonl"
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            build_env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                    "COMFYVIEW_APP_DATA_DIR": str(ws.app_data_dir / "com.kill9.comfyview"),
                    "COMFYVIEW_V3_DATA": str(_v3_data_dir(ws)),
                    "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                },
            )
            build_proc = subprocess.run(
                [
                    str(py_info.path), "-B", "-X", "utf8", "-m", "v3.base_suite", "build",
                    "--out", str(ro_base),
                    "--pool", str(pool_file),
                    "--danbooru-csv", str(bundled_csv),
                    "--device", "cpu",
                    "--epochs", "2",
                    "--dim", "24",
                    "--layers", "2",
                    "--heads", "2",
                    "--rank", "4",
                    "--min-tag", "1",
                    "--min-danbooru", "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(build_proc.returncode, 0, f"stdout={build_proc.stdout}\nstderr={build_proc.stderr}")

            # Wipe transient %APPDATA% so cold-start begins completely clean
            if ws.app_data_dir.exists():
                shutil.rmtree(ws.app_data_dir)
            ws.app_data_dir.mkdir(parents=True, exist_ok=True)
            app_root = ws.app_data_dir / "com.kill9.comfyview"
            app_root.mkdir(parents=True, exist_ok=True)

            def _snapshot_tree(root: Path) -> dict[str, tuple[int, int]]:
                snap: dict[str, tuple[int, int]] = {}
                for dirpath, _, filenames in os.walk(root):
                    for fn in filenames:
                        p = Path(dirpath) / fn
                        st = p.stat()
                        snap[p.relative_to(root).as_posix()] = (st.st_size, st.st_mtime_ns)
                return snap

            for dirpath, _, filenames in os.walk(pack_ro):
                for fn in filenames:
                    os.chmod(Path(dirpath) / fn, stat.S_IREAD)
            before_snap = _snapshot_tree(pack_ro)

            try:
                # 1. Create Keep-only curated Authorized Library Folder (PNG + WebP + JPEG, zero requests_*.jsonl)
                keep_only_dir = ws.root / "AuthorizedKeepOnly"
                (keep_only_dir / "_Keep").mkdir(parents=True, exist_ok=True)
                comfy_db = app_root / ".image_manager_v3.db"

                keep_prompts = [
                    "1girl, solo, silver hair, blue eyes, ribbon, white dress, flower, garden, sunlight, smile",
                    "1girl, solo, long hair, blue eyes, ribbon, white dress, flower, park, sunlight, smile",
                    "1girl, solo, blonde hair, blue eyes, ribbon, white dress, garden, outdoors, smile",
                    "1girl, solo, short hair, blue eyes, ribbon, white dress, flower, garden, blush",
                    "1girl, solo, silver hair, long hair, ribbon, white dress, sunlight, park, standing",
                    "1girl, solo, blonde hair, long hair, ribbon, white dress, flower, outdoors, smile",
                ]
                # Index 2 moved WebP files in `.image_manager_v3.db` (`images INNER JOIN image_prompts`) under pre-move root paths
                with contextlib.closing(sqlite3.connect(str(comfy_db))) as cdb:
                    cdb.execute("CREATE TABLE images (id INTEGER PRIMARY KEY, path TEXT UNIQUE)")
                    cdb.execute("CREATE TABLE image_prompts (image_id INTEGER PRIMARY KEY, prompt TEXT)")
                    for i, p in enumerate(keep_prompts):
                        if i < 2:
                            (keep_only_dir / "_Keep" / f"k{i}.webp").write_bytes(make_webp(16, 16, include_exif=False))
                            cdb.execute("INSERT INTO images(id, path) VALUES (?, ?)", (i + 1, str(keep_only_dir / f"k{i}.webp")))
                            cdb.execute("INSERT INTO image_prompts(image_id, prompt) VALUES (?, ?)", (i + 1, p))
                        elif i < 4:
                            (keep_only_dir / "_Keep" / f"k{i}.png").write_bytes(make_comfy_png(positive=p, width=16, height=16))
                        else:
                            (keep_only_dir / "_Keep" / f"k{i}.jpg").write_bytes(make_jpeg(16, 16, parameters=f"{p}\nSteps: 20"))
                    cdb.commit()

                cold_env = _v3_env(
                    ws,
                    reg,
                    {
                        "PYTHONNOUSERSITE": "1",
                        "PYTHONDONTWRITEBYTECODE": "1",
                        "PYTHONUTF8": "1",
                        "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                        "COMFYVIEW_APP_DATA_DIR": str(app_root),
                        "COMFYVIEW_V3_DATA": str(_v3_data_dir(ws)),
                        "COMFYVIEW_BASE_SUITE_DIR": str(ro_base),
                        "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                        "COMFYVIEW_DB": str(comfy_db),
                    },
                )

                with JsonRpcClient(
                    [py_info.path, "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                    cwd=unrelated_cwd,
                    env=cold_env,
                    tracker=ws.tracker,
                ) as client:
                    # A. Keep-only partial-split cold start
                    f_list = client.call(
                        "lora_retrain",
                        {"action": "folders", "scan_roots": [str(keep_only_dir)]},
                        timeout=30.0,
                    )
                    self.assertEqual(len(f_list["folders"]), 1)
                    self.assertEqual(f_list["folders"][0]["n_keep"], 6)
                    self.assertEqual(f_list["folders"][0]["n_trash"], 0)
                    self.assertEqual(f_list["folders"][0]["n_root"], 0)

                    mark_res = client.call(
                        "lora_retrain",
                        {"action": "mark", "folder": str(keep_only_dir), "done": True, "scan_roots": [str(keep_only_dir)]},
                        timeout=30.0,
                    )
                    self.assertTrue(mark_res["done"])

                    retrain_ko = client.call(
                        "lora_retrain",
                        {
                            "action": "train",
                            "device": "cpu",
                            "scan_roots": [str(keep_only_dir)],
                            "comfy_db": str(comfy_db),
                            "sim_n": 20,
                        },
                        timeout=120.0,
                    )
                    self.assertEqual(retrain_ko["status"], "promoted", f"Keep-only retrain failed: {retrain_ko}")
                    self.assertEqual(retrain_ko["metrics"]["trained_loras"], ["keep"])
                    self.assertTrue(retrain_ko["metrics"]["dpo"]["skipped"])
                    self.assertTrue(retrain_ko["metrics"]["critic"]["skipped"])
                    user_suite = _v3_data_dir(ws) / "lm_lora_suite"
                    meta_ko = json.loads((user_suite / "active_meta.json").read_text(encoding="utf-8"))
                    self.assertEqual(meta_ko["mode"], "personalized")
                    self.assertEqual(meta_ko["loras"], ["keep"])
                    pol_ko = json.loads((user_suite / "policy.json").read_text(encoding="utf-8"))
                    self.assertEqual(pol_ko["exploit"]["w_ts"], 0.0)
                    self.assertGreater(pol_ko["exploit"]["w_keep"], 0.0)
                    self.assertEqual(pol_ko["exploit"]["w_fail"], 0.0)
                    self.assertEqual(pol_ko["exploit"]["w_ml_step"], 0.0)
                    self.assertFalse((_v3_data_dir(ws) / "kb" / "failure_ml.pt").exists())

                    # Unmark Keep-only folder and remove user suite to test full Keep + Trash + Pass cold start
                    client.call(
                        "lora_retrain",
                        {"action": "mark", "folder": str(keep_only_dir), "done": False, "scan_roots": [str(keep_only_dir)]},
                        timeout=30.0,
                    )
                    client.call("unload_vram", timeout=30.0)
                    shutil.rmtree(user_suite)

                    # B. Measure Base Mode baseline distribution
                    base_prod = client.call(
                        "produce",
                        {
                            "count": 25,
                            "pair_share": 0.0,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "cpu",
                            "seed": 123,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )

                    # Curate Keep (10) + Trash (10) + Pass (14) across PNG, JPEG, WebP
                    full_dir = ws.root / "UserCuratedFull"
                    (full_dir / "_Keep").mkdir(parents=True, exist_ok=True)
                    (full_dir / "_Trash").mkdir(parents=True, exist_ok=True)
                    hair_opts = ["silver hair", "blonde hair", "long hair", "short hair"]
                    for i in range(10):
                        h = hair_opts[i % len(hair_opts)]
                        kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                        (full_dir / "_Keep" / f"k{i}.png").write_bytes(make_a1111_png(positive=kp, width=16, height=16))
                        tr = f"1girl, solo, {h}, red eyes, rain, dark, umbrella, crying, alley, shadow"
                        (full_dir / "_Trash" / f"t{i}.jpg").write_bytes(make_jpeg(16, 16, parameters=f"{tr}\nSteps: 20"))
                    for i in range(14):
                        h = hair_opts[i % len(hair_opts)]
                        ps = f"1girl, solo, {h}, indoors, library, book, chair, table, window, cafe"
                        (full_dir / f"p{i}.webp").write_bytes(make_webp(16, 16, parameters=f"{ps}\nSteps: 20"))

                    client.call(
                        "lora_retrain",
                        {"action": "mark", "folder": str(full_dir), "done": True, "scan_roots": [str(full_dir)]},
                        timeout=30.0,
                    )
                    retrain_full = client.call(
                        "lora_retrain",
                        {
                            "action": "train",
                            "device": "cpu",
                            "scan_roots": [str(full_dir)],
                            "comfy_db": str(comfy_db),
                            "sim_n": 20,
                        },
                        timeout=120.0,
                    )
                    self.assertEqual(retrain_full["status"], "promoted", f"Full retrain failed: {retrain_full}")
                    self.assertEqual(retrain_full["metrics"]["trained_loras"], ["keep", "fail"])
                    self.assertFalse(retrain_full["metrics"]["dpo"]["skipped"])
                    self.assertFalse(retrain_full["metrics"]["critic"].get("skipped", False))
                    self.assertTrue((_v3_data_dir(ws) / "kb" / "failure_ml.pt").is_file())
                    pol_full = json.loads((user_suite / "policy.json").read_text(encoding="utf-8"))
                    self.assertGreater(pol_full["exploit"]["w_keep"], 0.0)
                    self.assertGreater(pol_full["exploit"]["w_fail"], 0.0)
                    self.assertGreater(pol_full["exploit"]["w_ml_step"], 0.0)

                    # Measure Personalized Multi-LoRA output distribution shift
                    pers_prod = client.call(
                        "produce",
                        {
                            "count": 25,
                            "pair_share": 0.0,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "cpu",
                            "seed": 123,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )

                    kept_targets = {"ribbon", "white dress", "flower", "garden", "sunlight"}
                    trash_targets = {"rain", "dark", "umbrella", "crying", "alley"}

                    def _hits(prompts: list[str], targets: set[str]) -> int:
                        return sum(
                            1
                            for p in prompts
                            for t in (x.strip() for x in p.split(","))
                            if t in targets
                        )

                    self.assertGreater(
                        _hits(pers_prod["prompts"], kept_targets),
                        _hits(base_prod["prompts"], kept_targets),
                    )
                    self.assertLessEqual(
                        _hits(pers_prod["prompts"], trash_targets),
                        _hits(base_prod["prompts"], trash_targets),
                    )

                self.assertEqual(_snapshot_tree(pack_ro), before_snap, "Read-only base_suite was mutated!")
            finally:
                for dirpath, _, filenames in os.walk(pack_ro):
                    for fn in filenames:
                        try:
                            os.chmod(Path(dirpath) / fn, stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_t1_fa7_11_reset_to_base_vram_unload_and_snapshot_rollback(self) -> None:
        import random
        import stat

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace() as ws:
            pack_ro = ws.root / "pack_ro"
            ro_tags = pack_ro / "tags"
            ro_base = pack_ro / "base_suite"
            unrelated_cwd = ws.root / "unrelated_cwd"
            ro_tags.mkdir(parents=True, exist_ok=True)
            unrelated_cwd.mkdir(parents=True, exist_ok=True)

            all_tags = [
                "1girl", "1boy", "solo", "hetero",
                "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
                "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
                "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
                "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
                "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
            ]
            bundled_csv = ro_tags / "danbooru.csv"
            bundled_csv.write_text(
                "\n".join(f"{t},0,500000," for t in all_tags) + "\n",
                encoding="utf-8",
            )

            rng = random.Random(20261211)
            scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
            pool_lines = []
            for i in range(40):
                pool_lines.append(
                    json.dumps({
                        "id": 3000 + i,
                        "score": 100 - i,
                        "rating": "g",
                        "general": ["1girl", "solo"] + rng.sample(scene_pool, 10),
                    })
                )
                pool_lines.append(
                    json.dumps({
                        "id": 4000 + i,
                        "score": 90 - i,
                        "rating": "g",
                        "general": ["1girl", "1boy", "hetero"] + rng.sample(scene_pool, 10),
                    })
                )
            pool_file = ws.root / "reset_pool.jsonl"
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            app_root = ws.app_data_dir / "com.kill9.comfyview"
            v3_data = _v3_data_dir(ws)
            build_env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                    "COMFYVIEW_APP_DATA_DIR": str(app_root),
                    "COMFYVIEW_V3_DATA": str(v3_data),
                    "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                },
            )
            build_proc = subprocess.run(
                [
                    str(py_info.path), "-B", "-X", "utf8", "-m", "v3.base_suite", "build",
                    "--out", str(ro_base),
                    "--pool", str(pool_file),
                    "--danbooru-csv", str(bundled_csv),
                    "--device", "auto",
                    "--epochs", "2",
                    "--dim", "24",
                    "--layers", "2",
                    "--heads", "2",
                    "--rank", "4",
                    "--min-tag", "1",
                    "--min-danbooru", "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
            )
            self.assertEqual(build_proc.returncode, 0, f"stdout={build_proc.stdout}\nstderr={build_proc.stderr}")

            # Reset %APPDATA% cleanly and seed a valid personalized user suite + user critic checkpoint
            if ws.app_data_dir.exists():
                shutil.rmtree(ws.app_data_dir)
            app_root.mkdir(parents=True, exist_ok=True)
            user_suite = v3_data / "lm_lora_suite"
            kb_dir = v3_data / "kb"
            shutil.copytree(ro_base, user_suite)
            kb_dir.mkdir(parents=True, exist_ok=True)

            # Create personalized active_meta.json, policy.json, and matching critic checkpoint
            (user_suite / "active_meta.json").write_text(
                json.dumps({
                    "mode": "personalized",
                    "schema_version": 1,
                    "at": "2026-12-11 11:30",
                    "loras": ["keep", "fail"],
                }),
                encoding="utf-8",
            )
            (user_suite / "policy.json").write_text(
                json.dumps({
                    "exploit": {"w_ts": 0.0, "w_keep": 0.7, "w_fail": 0.6, "w_ml_step": 0.5, "novel_bonus": 1.2},
                    "explore_arms": {},
                    "arm_stats": {"exploit": {"n": 2, "k": 1}},
                }),
                encoding="utf-8",
            )
            user_critic = kb_dir / "failure_ml.pt"
            seed_critic_code = (
                "import json, sys; "
                "from v3.lm import build_comp_tables; "
                "from v3.failure_ml import InteractionCriticNet, _save_critic_checkpoint; "
                "vocab = json.loads(open(sys.argv[1], encoding='utf-8').read())['vocab']; "
                "c_vocab = ['<pad>'] + [t for t in vocab if not t.startswith('<')]; "
                "c_meta = build_comp_tables(c_vocab); "
                "net = InteractionCriticNet(len(c_vocab), c_meta); "
                "_save_critic_checkpoint(net, c_vocab, c_meta, {}, n_rows=8, out_path=sys.argv[2], "
                "trained_rounds={'u1'}, oos_metrics={'trash_auc': 0.72, 'keep_auc': 0.70})"
            )
            c_proc = subprocess.run(
                [str(py_info.path), "-B", "-X", "utf8", "-c", seed_critic_code, str(user_suite / "corpus.json"), str(user_critic)],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(c_proc.returncode, 0, c_proc.stderr)
            self.assertTrue(user_critic.is_file())

            def _snapshot_tree(root: Path) -> dict[str, tuple[int, int]]:
                snap: dict[str, tuple[int, int]] = {}
                for dirpath, _, filenames in os.walk(root):
                    for fn in filenames:
                        p = Path(dirpath) / fn
                        st = p.stat()
                        snap[p.relative_to(root).as_posix()] = (st.st_size, st.st_mtime_ns)
                return snap

            for dirpath, _, filenames in os.walk(pack_ro):
                for fn in filenames:
                    os.chmod(Path(dirpath) / fn, stat.S_IREAD)
            before_snap = _snapshot_tree(pack_ro)

            try:
                worker_env = _v3_env(
                    ws,
                    reg,
                    {
                        "PYTHONNOUSERSITE": "1",
                        "PYTHONDONTWRITEBYTECODE": "1",
                        "PYTHONUTF8": "1",
                        "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                        "COMFYVIEW_APP_DATA_DIR": str(app_root),
                        "COMFYVIEW_V3_DATA": str(v3_data),
                        "COMFYVIEW_BASE_SUITE_DIR": str(ro_base),
                        "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(bundled_csv),
                    },
                )

                with JsonRpcClient(
                    [py_info.path, "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                    cwd=unrelated_cwd,
                    env=worker_env,
                    tracker=ws.tracker,
                ) as client:
                    p1 = client.call("ping", timeout=30.0)
                    pid1 = int(p1["pid"])

                    # 1. Personalized suite active & loaded on `device="auto"` (CUDA locally, CPU fallback on CI)
                    fd_pers = client.call("lora_retrain", {"action": "folders"}, timeout=30.0)
                    self.assertEqual(fd_pers["active_model"].get("mode"), "personalized")
                    self.assertGreater(fd_pers["policy"]["exploit"]["w_keep"], 0.0)

                    pers_prod = client.call(
                        "produce",
                        {
                            "count": 6,
                            "pair_share": 0.5,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "auto",
                            "seed": 2026,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(pers_prod["prompts"]), 6)
                    st_loaded = client.call("status", timeout=15.0)
                    self.assertTrue(st_loaded.get("loaded"), f"Expected resident models loaded: {st_loaded}")

                    # 2. Reset to Base: must unload VRAM first, archive suite + critic, revert to Base Mode
                    reset_res = client.call("lora_retrain", {"action": "reset_to_base"}, timeout=30.0)
                    self.assertEqual(reset_res["status"], "reset_to_base")
                    snap_name = str(reset_res["snapshot"])
                    self.assertTrue(snap_name.startswith("prev_before_reset_"))

                    st_after_reset = client.call("status", timeout=15.0)
                    self.assertEqual(
                        st_after_reset.get("loaded"),
                        [],
                        f"VRAM must be unloaded during reset_to_base: {st_after_reset}",
                    )
                    self.assertEqual(int(client.call("ping", timeout=15.0)["pid"]), pid1)
                    self.assertFalse((user_suite / "best.pt").exists())
                    self.assertFalse(user_critic.exists())
                    self.assertTrue((user_suite / snap_name / "best.pt").is_file())
                    self.assertTrue((user_suite / snap_name / "failure_ml.pt").is_file())

                    # 3. Verify Base Mode status, zeroed policy, history entry, and Taste-Free generation
                    fd_base = client.call("lora_retrain", {"action": "folders"}, timeout=30.0)
                    self.assertEqual(fd_base["active_model"].get("mode"), "base")
                    self.assertEqual(fd_base["active_model"].get("label"), "Danbooru Base (Taste-Free)")
                    self.assertEqual(fd_base["policy"]["exploit"]["w_keep"], 0.0)
                    self.assertEqual(fd_base["policy"]["exploit"]["w_fail"], 0.0)
                    self.assertEqual(fd_base["policy"]["exploit"]["w_ml_step"], 0.0)
                    snap_info = next((s for s in fd_base["snapshots"] if s["name"] == snap_name), None)
                    self.assertIsNotNone(snap_info, f"Expected {snap_name} in snapshots: {fd_base['snapshots']}")
                    assert snap_info is not None
                    self.assertTrue(snap_info["has_critic"])
                    self.assertEqual(fd_base["history"][0]["status"], "reset_to_base")
                    self.assertEqual(fd_base["history"][0]["snapshot_dir"], snap_name)

                    base_prod = client.call(
                        "produce",
                        {
                            "count": 6,
                            "pair_share": 0.5,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "auto",
                            "seed": 2026,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(base_prod["prompts"]), 6)
                    self.assertTrue(all(p.strip() for p in base_prod["prompts"]))

                    # 4. 1-click rollback from prev_before_reset_* restores personalized suite + critic with ZERO orphan dir
                    rb_res = client.call(
                        "lora_retrain",
                        {"action": "rollback", "snapshot": snap_name},
                        timeout=30.0,
                    )
                    self.assertEqual(rb_res["status"], "rolled_back")
                    self.assertEqual(rb_res["restored"], snap_name)
                    self.assertEqual(
                        rb_res["backup"],
                        "",
                        f"Rollback from Base Mode must not create empty orphan backup dir: {rb_res}",
                    )
                    self.assertEqual(client.call("status", timeout=15.0).get("loaded"), [])
                    orphans = [p.name for p in user_suite.iterdir() if p.name.startswith("prev_before_rollback_")]
                    self.assertEqual(orphans, [], f"Found orphan rollback dirs: {orphans}")
                    self.assertTrue((user_suite / "best.pt").is_file())
                    self.assertTrue(user_critic.is_file())

                    fd_restored = client.call("lora_retrain", {"action": "folders"}, timeout=30.0)
                    self.assertEqual(fd_restored["active_model"].get("mode"), "personalized")
                    self.assertGreater(fd_restored["policy"]["exploit"]["w_keep"], 0.0)

                    restored_prod = client.call(
                        "produce",
                        {
                            "count": 4,
                            "pair_share": 0.5,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "auto",
                            "seed": 2026,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(restored_prod["prompts"]), 4)
                    self.assertEqual(int(client.call("ping", timeout=15.0)["pid"]), pid1)

                self.assertEqual(_snapshot_tree(pack_ro), before_snap, "Read-only base_suite was mutated!")
            finally:
                for dirpath, _, filenames in os.walk(pack_ro):
                    for fn in filenames:
                        try:
                            os.chmod(Path(dirpath) / fn, stat.S_IWRITE | stat.S_IREAD)
                        except OSError:
                            pass

    def test_t1_fa7_12_track1_lightweight_bootstrap_to_personalization_and_reset_journey(self) -> None:
        """Complete Track 1 standalone journey: lightweight cold boot -> consented loopback HTTP
        pack bootstrap (built via scripts/build_ai_composer_packs.py) -> Taste-Free Base Produce ->
        _Keep/_Trash/Pass curation -> cold-start Retrain & Verify -> personalized Produce with
        Workshop ban filter sync -> Reset to Base -> prev_before_reset_* snapshot rollback."""
        import random
        import stat
        from scripts import build_ai_composer_packs as bap

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace(prefix="t1_fa7_12_") as ws:
            # 1. Build a verified Taste-Free Base Suite via v3.base_suite (`device="auto"`)
            all_tags = [
                "1girl", "1boy", "solo", "hetero",
                "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
                "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
                "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
                "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
                "rain", "dark", "umbrella", "crying", "alley", "shadow",
                "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
            ]
            danbooru_csv = ws.temp_dir / "danbooru.csv"
            danbooru_csv.write_text(
                "\n".join(f"{t},0,500000," for t in all_tags) + "\n",
                encoding="utf-8",
            )
            rng = random.Random(20261212)
            scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
            pool_lines = []
            for i in range(40):
                pool_lines.append(
                    json.dumps({
                        "id": 5000 + i,
                        "score": 100 - i,
                        "rating": "g",
                        "general": ["1girl", "solo"] + rng.sample(scene_pool, 10),
                    })
                )
                pool_lines.append(
                    json.dumps({
                        "id": 6000 + i,
                        "score": 90 - i,
                        "rating": "g",
                        "general": ["1girl", "1boy", "hetero"] + rng.sample(scene_pool, 10),
                    })
                )
            pool_file = ws.temp_dir / "track1_pool.jsonl"
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            built_base_dir = ws.temp_dir / "built_base_suite"
            build_env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                    "COMFYVIEW_APP_DATA_DIR": str(ws.temp_dir / "build_appdata"),
                    "COMFYVIEW_V3_DATA": str(ws.temp_dir / "build_appdata" / "preference-lab" / "v3"),
                    "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(danbooru_csv),
                },
            )
            b_proc = subprocess.run(
                [
                    str(py_info.path), "-B", "-X", "utf8", "-m", "v3.base_suite", "build",
                    "--out", str(built_base_dir),
                    "--pool", str(pool_file),
                    "--danbooru-csv", str(danbooru_csv),
                    "--device", "auto",
                    "--epochs", "2",
                    "--dim", "24",
                    "--layers", "2",
                    "--heads", "2",
                    "--rank", "4",
                    "--min-tag", "1",
                    "--min-danbooru", "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            self.assertEqual(b_proc.returncode, 0, f"STDOUT={b_proc.stdout}\nSTDERR={b_proc.stderr}")

            # 2. Package base_pack + portable runtime pack + manifest using scripts/build_ai_composer_packs.py
            packs_dir = ws.temp_dir / "release_packs"
            base_desc = bap.build_base_pack(
                repo_root=ws.repo_root,
                base_suite_dir=built_base_dir,
                danbooru_csv=danbooru_csv,
                out_dir=packs_dir,
                version="0.7.0",
                python_exe=str(py_info.path),
            )

            py_probe = json.loads(
                subprocess.check_output(
                    [
                        str(py_info.path),
                        "-c",
                        "import json, site, sys; print(json.dumps({"
                        "'base_prefix': sys.base_prefix, "
                        "'ver': f'{sys.version_info.major}.{sys.version_info.minor}.0', "
                        "'xy': f'{sys.version_info.major}{sys.version_info.minor}', "
                        "'sites': site.getsitepackages()"
                        "}))",
                    ],
                    text=True,
                    encoding="utf-8",
                    timeout=15,
                )
            )
            py_base = Path(py_probe["base_prefix"])
            py_xy = str(py_probe["xy"])
            seed_rt = ws.temp_dir / "seed_portable_rt"
            seed_rt.mkdir(parents=True, exist_ok=True)
            real_py = py_base / "python.exe"
            if not real_py.is_file():
                real_py = Path(py_info.path).resolve()
            shutil.copy2(real_py, seed_rt / "python.exe")
            for dll_name in (f"python{py_xy}.dll", "python3.dll"):
                for sdir in (py_base, Path(py_info.path).resolve().parent):
                    cand = sdir / dll_name
                    if cand.is_file():
                        shutil.copy2(cand, seed_rt / dll_name)
                        break
            extra_pth = [str(py_base / "Lib"), str(py_base / "DLLs"), *py_probe["sites"]]
            cpu_desc = bap.build_runtime_pack(
                tier="cpu",
                out_dir=packs_dir,
                version="0.7.0",
                from_runtime_dir=seed_rt,
                python_version=str(py_probe["ver"]),
                vcpp_search_dirs=[py_base, Path(py_info.path).resolve().parent],
                extra_pth_entries=extra_pth,
                skip_smoke=True,
            )
            cuda_desc = bap.build_runtime_pack(
                tier="cuda",
                out_dir=packs_dir,
                version="0.7.0",
                from_runtime_dir=seed_rt,
                python_version=str(py_probe["ver"]),
                vcpp_search_dirs=[py_base, Path(py_info.path).resolve().parent],
                extra_pth_entries=extra_pth,
                skip_smoke=True,
            )
            manifest_path = packs_dir / "ai-composer-manifest.json"
            bap.write_manifest(
                out_path=manifest_path,
                version="0.7.0",
                base_pack=base_desc,
                runtime_cpu=cpu_desc,
                runtime_cuda=cuda_desc,
            )

            # 3. Serve built packs over loopback HTTP; isolate lightweight comfyview-gpui.exe in read-only dir
            light_dir = ws.root / "lightweight_install"
            light_dir.mkdir(parents=True, exist_ok=True)
            light_exe = light_dir / gpui_info.path.name
            shutil.copy2(gpui_info.path, light_exe)
            os.chmod(light_exe, stat.S_IREAD)

            external_cwd = ws.root / "external_cwd"
            external_cwd.mkdir(parents=True, exist_ok=True)
            iso_appdata = ws.root / "clean_appdata"
            app_root = iso_appdata / "com.kill9.comfyview"
            v3_data = app_root / "preference-lab" / "v3"
            iso_appdata.mkdir(parents=True, exist_ok=True)

            hits: list[str] = []
            hit_lock = threading.Lock()

            class PackReleaseHandler(http.server.BaseHTTPRequestHandler):
                def do_GET(self) -> None:
                    fname = self.path.lstrip("/")
                    with hit_lock:
                        hits.append(fname)
                    target = packs_dir / fname
                    if not target.is_file():
                        self.send_response(404)
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    data = target.read_bytes()
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(data)))
                    self.end_headers()
                    self.wfile.write(data)

                def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                    return

            port = alloc_port()
            server = http.server.ThreadingHTTPServer(("127.0.0.1", port), PackReleaseHandler)
            threading.Thread(target=server.serve_forever, daemon=True).start()

            bare_env = bap.build_bare_environment(
                iso_appdata,
                {
                    "COMFYVIEW_RELEASE_BASE_URL": f"http://127.0.0.1:{port}",
                    "COMFYVIEW_BOOTSTRAP_MANIFEST_PATH": str(manifest_path),
                    "COMFYVIEW_DETECT_NVIDIA": "1",
                },
            )
            try:
                # 4. Lightweight cold boot -> uninstalled status with ZERO network hits
                st0 = subprocess.run(
                    [str(light_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(external_cwd),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st0.returncode, 0, st0.stderr)
                st0_json = json.loads(st0.stdout)
                self.assertFalse(st0_json["ready"])
                self.assertTrue(st0_json["missing_runtime"])
                self.assertTrue(st0_json["missing_base_pack"])
                self.assertEqual(hits, [], "Unconsented cold boot must make zero HTTP requests")

                # 5. User-consented loopback HTTP bootstrap into %APPDATA%
                inst = subprocess.run(
                    [str(light_exe), "ai-bootstrap", "install", "--tier", "cuda", "--target", "appdata", "--json"],
                    cwd=str(external_cwd),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=120,
                    check=False,
                )
                self.assertEqual(inst.returncode, 0, f"Bootstrap install failed:\n{inst.stderr}")
                inst_json = json.loads(inst.stdout)
                self.assertFalse(inst_json["already_ready"])
                self.assertTrue(inst_json["health_checked"])
                self.assertGreater(len(hits), 0)

                st1 = subprocess.run(
                    [str(light_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(external_cwd),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st1.returncode, 0, st1.stderr)
                st1_json = json.loads(st1.stdout)
                self.assertTrue(st1_json["ready"])
                self.assertEqual(st1_json["runtime_provenance"], "portable_app_data")

                # 6. Launch installed portable runtime ml_worker (PATH stripped, external CWD)
                boot_pack_root = app_root / "ai-composer"
                boot_py = boot_pack_root / "runtime" / "python.exe"
                self.assertTrue(boot_py.is_file())
                worker_env = bap.build_bare_environment(
                    iso_appdata,
                    {
                        "COMFYVIEW_TOOLS_DIR": str(boot_pack_root / "tools"),
                        "COMFYVIEW_BASE_SUITE_DIR": str(boot_pack_root / "base_suite"),
                        "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(boot_pack_root / "tags" / "danbooru.csv"),
                        "COMFYVIEW_LEXICON_BIN": str(light_exe),
                    },
                )

                with JsonRpcClient(
                    [str(boot_py), "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                    cwd=external_cwd,
                    env=worker_env,
                    tracker=ws.tracker,
                ) as client:
                    pid1 = int(client.call("ping", timeout=30.0)["pid"])

                    # Taste-Free Base status & Produce on device="auto"
                    fd_base = client.call("lora_retrain", {"action": "folders"}, timeout=30.0)
                    self.assertEqual(fd_base["active_model"].get("mode"), "base")
                    base_prod = client.call(
                        "produce",
                        {
                            "count": 10,
                            "pair_share": 0.0,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "auto",
                            "seed": 77,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(base_prod["prompts"]), 10)

                    # Curate _Keep / _Trash / Pass folder across PNG, JPEG, WebP
                    curated = ws.root / "Track1Curated"
                    (curated / "_Keep").mkdir(parents=True, exist_ok=True)
                    (curated / "_Trash").mkdir(parents=True, exist_ok=True)
                    hairs = ["silver hair", "blonde hair", "long hair", "short hair"]
                    for i in range(10):
                        h = hairs[i % len(hairs)]
                        kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                        (curated / "_Keep" / f"k{i}.png").write_bytes(make_a1111_png(positive=kp, width=16, height=16))
                        tr = f"1girl, solo, {h}, red eyes, rain, dark, umbrella, crying, alley, shadow"
                        (curated / "_Trash" / f"t{i}.jpg").write_bytes(make_jpeg(16, 16, parameters=f"{tr}\nSteps: 20"))
                    for i in range(12):
                        h = hairs[i % len(hairs)]
                        ps = f"1girl, solo, {h}, indoors, library, book, chair, table, window, cafe"
                        (curated / f"p{i}.webp").write_bytes(make_webp(16, 16, parameters=f"{ps}\nSteps: 20"))

                    client.call(
                        "lora_retrain",
                        {"action": "mark", "folder": str(curated), "done": True, "scan_roots": [str(curated)]},
                        timeout=30.0,
                    )
                    retrain_res = client.call(
                        "lora_retrain",
                        {
                            "action": "train",
                            "device": "auto",
                            "scan_roots": [str(curated)],
                            "sim_n": 20,
                        },
                        timeout=180.0,
                    )
                    self.assertEqual(retrain_res["status"], "promoted", f"Track 1 retrain failed: {retrain_res}")

                    # Personalized Produce with Workshop effective ban sync (removeTags - exemptTags)
                    remove_tags = [str(t) for t in WORKSHOP_RULES["removeTags"]]  # type: ignore[index]
                    exempt_tags = set(str(t) for t in WORKSHOP_RULES["exemptTags"])  # type: ignore[index]
                    workshop_ban = [t for t in remove_tags if t not in exempt_tags] + ["school uniform"]
                    pers_prod = client.call(
                        "produce",
                        {
                            "count": 10,
                            "pair_share": 0.0,
                            "explore": 0.0,
                            "anti_near": False,
                            "ban": workshop_ban,
                            "device": "auto",
                            "seed": 77,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(pers_prod["prompts"]), 10)
                    for p in pers_prod["prompts"]:
                        tags = [t.strip().lower() for t in p.split(",")]
                        self.assertNotIn("school uniform", tags)

                    # Reset to Base -> prev_before_reset_* snapshot rollback
                    reset_res = client.call("lora_retrain", {"action": "reset_to_base"}, timeout=30.0)
                    self.assertEqual(reset_res["status"], "reset_to_base")
                    snap_name = str(reset_res["snapshot"])
                    self.assertTrue(snap_name.startswith("prev_before_reset_"))
                    self.assertEqual(client.call("status", timeout=15.0).get("loaded"), [])
                    self.assertEqual(
                        client.call("lora_retrain", {"action": "folders"}, timeout=30.0)["active_model"].get("mode"),
                        "base",
                    )

                    rb_res = client.call(
                        "lora_retrain",
                        {"action": "rollback", "snapshot": snap_name},
                        timeout=30.0,
                    )
                    self.assertEqual(rb_res["status"], "rolled_back")
                    self.assertEqual(
                        client.call("lora_retrain", {"action": "folders"}, timeout=30.0)["active_model"].get("mode"),
                        "personalized",
                    )
                    self.assertEqual(int(client.call("ping", timeout=15.0)["pid"]), pid1)
            finally:
                server.shutdown()
                server.server_close()
                try:
                    os.chmod(light_exe, stat.S_IWRITE | stat.S_IREAD)
                except OSError:
                    pass

    def test_t1_fa7_13_track2_full_offline_layout_zero_network_job_cancel_and_vram_unload(self) -> None:
        """Complete Track 2 Full-Offline journey: staged pre-bundled layout -> read-only install
        tree -> ZERO network requests -> immediate offline Base Produce (`device="auto"`) ->
        user folder LoRA retraining -> idle VRAM auto-unload -> Win32 Job Object instant cancel."""
        import random
        from scripts import build_ai_composer_packs as bap
        from tests.e2e.lib.process_utils import IS_WINDOWS, ProcessTracker, Win32JobObject, wait_for_exit

        reg = TargetRegistry()
        py_info = reg.require("python")
        gpui_info = reg.require("gpui-app")
        assert py_info.path is not None and gpui_info.path is not None

        with TempWorkspace(prefix="t1_fa7_13_") as ws:
            all_tags = [
                "1girl", "1boy", "solo", "hetero",
                "silver_hair", "blue_eyes", "long_hair", "short_hair", "blonde_hair", "red_eyes",
                "smile", "blush", "looking_at_viewer", "standing", "sitting", "outdoors", "indoors",
                "classroom", "school_uniform", "skirt", "shirt", "hat", "day", "night",
                "ribbon", "white_dress", "flower", "garden", "sunlight", "park",
                "window", "library", "book", "chair", "table", "cafe", "tea", "clouds",
            ]
            danbooru_csv = ws.temp_dir / "danbooru.csv"
            danbooru_csv.write_text(
                "\n".join(f"{t},0,500000," for t in all_tags) + "\n",
                encoding="utf-8",
            )
            rng = random.Random(20261213)
            scene_pool = [t for t in all_tags if t not in ("1girl", "1boy", "solo", "hetero")]
            pool_lines = []
            for i in range(40):
                pool_lines.append(
                    json.dumps({
                        "id": 7000 + i,
                        "score": 100 - i,
                        "rating": "g",
                        "general": ["1girl", "solo"] + rng.sample(scene_pool, 10),
                    })
                )
                pool_lines.append(
                    json.dumps({
                        "id": 8000 + i,
                        "score": 90 - i,
                        "rating": "g",
                        "general": ["1girl", "1boy", "hetero"] + rng.sample(scene_pool, 10),
                    })
                )
            pool_file = ws.temp_dir / "track2_pool.jsonl"
            pool_file.write_text("\n".join(pool_lines) + "\n", encoding="utf-8")

            built_base_dir = ws.temp_dir / "built_base_suite"
            build_env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_LEXICON_BIN": str(gpui_info.path),
                    "COMFYVIEW_APP_DATA_DIR": str(ws.temp_dir / "build_appdata"),
                    "COMFYVIEW_V3_DATA": str(ws.temp_dir / "build_appdata" / "preference-lab" / "v3"),
                    "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(danbooru_csv),
                },
            )
            b_proc = subprocess.run(
                [
                    str(py_info.path), "-B", "-X", "utf8", "-m", "v3.base_suite", "build",
                    "--out", str(built_base_dir),
                    "--pool", str(pool_file),
                    "--danbooru-csv", str(danbooru_csv),
                    "--device", "auto",
                    "--epochs", "2",
                    "--dim", "24",
                    "--layers", "2",
                    "--heads", "2",
                    "--rank", "4",
                    "--min-tag", "1",
                    "--min-danbooru", "200",
                ],
                cwd=ws.repo_root / "tools",
                env=build_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            self.assertEqual(b_proc.returncode, 0, f"STDOUT={b_proc.stdout}\nSTDERR={b_proc.stderr}")

            packs_dir = ws.temp_dir / "release_packs"
            base_desc = bap.build_base_pack(
                repo_root=ws.repo_root,
                base_suite_dir=built_base_dir,
                danbooru_csv=danbooru_csv,
                out_dir=packs_dir,
                version="0.7.0",
                python_exe=str(py_info.path),
            )
            py_probe = json.loads(
                subprocess.check_output(
                    [
                        str(py_info.path),
                        "-c",
                        "import json, site, sys; print(json.dumps({"
                        "'base_prefix': sys.base_prefix, "
                        "'ver': f'{sys.version_info.major}.{sys.version_info.minor}.0', "
                        "'xy': f'{sys.version_info.major}{sys.version_info.minor}', "
                        "'sites': site.getsitepackages()"
                        "}))",
                    ],
                    text=True,
                    encoding="utf-8",
                    timeout=15,
                )
            )
            py_base = Path(py_probe["base_prefix"])
            py_xy = str(py_probe["xy"])
            seed_rt = ws.temp_dir / "seed_portable_rt"
            seed_rt.mkdir(parents=True, exist_ok=True)
            real_py = py_base / "python.exe"
            if not real_py.is_file():
                real_py = Path(py_info.path).resolve()
            shutil.copy2(real_py, seed_rt / "python.exe")
            for dll_name in (f"python{py_xy}.dll", "python3.dll"):
                for sdir in (py_base, Path(py_info.path).resolve().parent):
                    cand = sdir / dll_name
                    if cand.is_file():
                        shutil.copy2(cand, seed_rt / dll_name)
                        break
            extra_pth = [str(py_base / "Lib"), str(py_base / "DLLs"), *py_probe["sites"]]
            cuda_desc = bap.build_runtime_pack(
                tier="cuda",
                out_dir=packs_dir,
                version="0.7.0",
                from_runtime_dir=seed_rt,
                python_version=str(py_probe["ver"]),
                vcpp_search_dirs=[py_base, Path(py_info.path).resolve().parent],
                extra_pth_entries=extra_pth,
                skip_smoke=True,
            )

            # Assemble real Track 2 Full-Offline layout via stage_full_offline + bare smoke test!
            full_offline_dir = ws.root / "ComfyView_Full_Offline"
            staged = bap.stage_full_offline(
                out_dir=full_offline_dir,
                exe_path=gpui_info.path,
                readme_path=ws.repo_root / "README.md",
                base_pack_archives=[packs_dir / s["file_name"] for s in base_desc["shards"]],
                runtime_pack_archives=[packs_dir / s["file_name"] for s in cuda_desc["shards"]],
                runtime_tier="cuda",
                version="0.7.0",
                run_smoke=True,
            )
            self.assertTrue(staged["smoke"]["ok"])
            self.assertTrue(staged["smoke"]["readonly_verified"])

            # Trap HTTP server: Track 2 Full-Offline must make ZERO HTTP requests
            trap_hits: list[str] = []

            class TrapHandler(http.server.BaseHTTPRequestHandler):
                def do_GET(self) -> None:
                    trap_hits.append(self.path)
                    self.send_response(500)
                    self.end_headers()

                def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                    return

            trap_port = alloc_port()
            trap_server = http.server.ThreadingHTTPServer(("127.0.0.1", trap_port), TrapHandler)
            threading.Thread(target=trap_server.serve_forever, daemon=True).start()

            bap._make_tree_readonly(full_offline_dir)
            before_snap = bap._snapshot_tree(full_offline_dir)
            external_cwd = ws.root / "external_cwd"
            external_cwd.mkdir(parents=True, exist_ok=True)
            iso_appdata = ws.root / "offline_appdata"
            iso_appdata.mkdir(parents=True, exist_ok=True)
            offline_exe = full_offline_dir / gpui_info.path.name
            ai_root = full_offline_dir / "ai-composer"
            offline_py = ai_root / "runtime" / "python.exe"

            try:
                bare_env = bap.build_bare_environment(
                    iso_appdata,
                    {
                        "COMFYVIEW_RELEASE_BASE_URL": f"http://127.0.0.1:{trap_port}",
                    },
                )
                # 1. Cold boot status & install bypass -> ZERO network requests
                st = subprocess.run(
                    [str(offline_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(external_cwd),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st.returncode, 0, st.stderr)
                st_json = json.loads(st.stdout)
                self.assertTrue(st_json["ready"])
                self.assertEqual(st_json["runtime_provenance"], "portable_beside_exe")
                self.assertEqual(st_json["installed_runtime_tier"], "cuda")

                bypass = subprocess.run(
                    [str(offline_exe), "ai-bootstrap", "install", "--tier", "cuda", "--target", "appdata", "--json"],
                    cwd=str(external_cwd),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(bypass.returncode, 0, bypass.stderr)
                self.assertTrue(json.loads(bypass.stdout)["already_ready"])
                self.assertEqual(trap_hits, [], f"Full-Offline layout made unexpected HTTP requests: {trap_hits}")

                # 2. Immediate offline Base Produce (`device="auto"`), user LoRA retrain & idle VRAM auto-unload
                worker_env = bap.build_bare_environment(
                    iso_appdata,
                    {
                        "COMFYVIEW_TOOLS_DIR": str(ai_root / "tools"),
                        "COMFYVIEW_BASE_SUITE_DIR": str(ai_root / "base_suite"),
                        "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(ai_root / "tags" / "danbooru.csv"),
                        "COMFYVIEW_LEXICON_BIN": str(offline_exe),
                        "COMFYVIEW_IDLE_UNLOAD_SECS": "1",
                    },
                )
                with JsonRpcClient(
                    [str(offline_py), "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "1"],
                    cwd=external_cwd,
                    env=worker_env,
                    tracker=ws.tracker,
                ) as client:
                    pid1 = int(client.call("ping", timeout=30.0)["pid"])
                    prod = client.call(
                        "produce",
                        {
                            "count": 4,
                            "pair_share": 0.5,
                            "explore": 0.0,
                            "anti_near": False,
                            "device": "auto",
                            "seed": 55,
                            "no_ledger": True,
                        },
                        timeout=90.0,
                    )
                    self.assertEqual(len(prod["prompts"]), 4)
                    self.assertTrue(client.call("status", timeout=15.0).get("loaded"))

                    # Wait for idle VRAM auto-unload on exact same resident PID
                    unloaded = False
                    deadline = time.monotonic() + 8.0
                    while time.monotonic() < deadline:
                        time.sleep(0.5)
                        st_idle = client.call("status", timeout=15.0)
                        if st_idle.get("ok") and st_idle.get("loaded") == []:
                            unloaded = True
                            break
                    self.assertTrue(unloaded, "Idle VRAM auto-unload did not trigger on Full-Offline runtime")
                    self.assertEqual(int(client.call("ping", timeout=15.0)["pid"]), pid1)

                    # Curate user folder & run offline LoRA retraining
                    user_folder = ws.root / "OfflineCurated"
                    (user_folder / "_Keep").mkdir(parents=True, exist_ok=True)
                    hairs = ["silver hair", "blonde hair", "long hair", "short hair"]
                    for i in range(6):
                        h = hairs[i % len(hairs)]
                        kp = f"1girl, solo, {h}, blue eyes, ribbon, white dress, flower, garden, sunlight, smile"
                        (user_folder / "_Keep" / f"k{i}.png").write_bytes(make_comfy_png(positive=kp, width=16, height=16))

                    client.call(
                        "lora_retrain",
                        {"action": "mark", "folder": str(user_folder), "done": True, "scan_roots": [str(user_folder)]},
                        timeout=30.0,
                    )
                    rt_res = client.call(
                        "lora_retrain",
                        {"action": "train", "device": "auto", "scan_roots": [str(user_folder)], "sim_n": 20},
                        timeout=180.0,
                    )
                    self.assertEqual(rt_res["status"], "promoted", f"Full-Offline retrain failed: {rt_res}")

                # 3. Win32 Job Object instant cancellation (`0` lingering `python.exe`)
                cancel_tracker = ProcessTracker(use_job_object=IS_WINDOWS)
                job = Win32JobObject(kill_on_close=True) if IS_WINDOWS else None
                proc = None
                try:
                    proc = cancel_tracker.spawn(
                        [str(offline_py), "-B", "-X", "utf8", "-u", "-W", "ignore", "-m", "v3.ml_worker", "--idle-unload-secs", "0"],
                        cwd=external_cwd,
                        env=worker_env,
                        stdin=subprocess.PIPE,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        bufsize=0,
                        text=False,
                    )
                    if job is not None:
                        job.assign_process(proc)
                    assert proc.stdin is not None and proc.stdout is not None
                    proc.stdin.write((json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}) + "\n").encode("utf-8"))
                    proc.stdin.flush()
                    ping_resp = json.loads(proc.stdout.readline().decode("utf-8", errors="replace"))
                    w_pid = int(ping_resp["result"]["pid"])
                    cancel_tracker.track_pid(w_pid)

                    proc.stdin.write(
                        (
                            json.dumps({
                                "jsonrpc": "2.0",
                                "id": 2,
                                "method": "produce",
                                "params": {
                                    "count": 2000,
                                    "pair_share": 0.5,
                                    "device": "auto",
                                    "seed": 999,
                                    "no_ledger": True,
                                },
                            }) + "\n"
                        ).encode("utf-8")
                    )
                    proc.stdin.flush()
                    time.sleep(0.05)

                    if job is not None:
                        job.close()
                        job = None
                    else:
                        cancel_tracker.terminate_all(timeout=2.0)

                    self.assertTrue(wait_for_exit(w_pid, timeout=3.0), f"Offline worker PID {w_pid} survived Job close")
                    cancel_tracker.assert_no_zombies(extra_pids=(w_pid,), timeout=2.0)
                finally:
                    if job is not None:
                        job.close()
                    if proc is not None:
                        for pipe in (proc.stdin, proc.stdout, proc.stderr):
                            if pipe is not None:
                                try:
                                    pipe.close()
                                except OSError:
                                    pass
                    cancel_tracker.terminate_all(timeout=2.0)

                # Zero mutations & zero bytecode inside read-only Full-Offline install tree
                self.assertEqual(bap._snapshot_tree(full_offline_dir), before_snap, "Read-only Full-Offline tree mutated!")
                self.assertEqual(list(full_offline_dir.rglob("*.pyc")), [])
                self.assertEqual(list(full_offline_dir.rglob("__pycache__")), [])
                self.assertEqual(trap_hits, [])
            finally:
                trap_server.shutdown()
                trap_server.server_close()
                bap._make_tree_writable(full_offline_dir)
