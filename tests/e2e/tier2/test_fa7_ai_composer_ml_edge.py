"""Tier 2 E2E boundary & negative tests for FA7: AI Composer, ComfyUI HTTP & Resident ML Worker."""

from __future__ import annotations

import hashlib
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
import zipfile
from pathlib import Path
from typing import Any

from tests.e2e.lib.oracles import JsonRpcClient, JsonRpcError
from tests.e2e.lib.process_utils import IS_WINDOWS, ProcessTracker, Win32JobObject, wait_for_exit
from tests.e2e.lib.targets import TargetRegistry
from tests.e2e.lib.workspace import TempWorkspace, alloc_port, e2e_test
from tests.e2e.tier1.test_fa7_ai_composer_ml import _seed_synthetic_suite, _v3_data_dir, _v3_env


def _start_node_error_comfyui(
    port: int,
) -> tuple[http.server.ThreadingHTTPServer, list[dict[str, Any]]]:
    recorded: list[dict[str, Any]] = []
    lock = threading.Lock()

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path == "/queue":
                body = json.dumps({"queue_running": [], "queue_pending": []}).encode("utf-8")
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
                    recorded.append(payload)
                resp = json.dumps(
                    {
                        "node_errors": {
                            "6": {"errors": [{"message": "invalid prompt node"}]}
                        }
                    }
                ).encode("utf-8")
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

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, recorded


@e2e_test(tier=2, area="FA7")
class TestFa7AiComposerMlEdge(unittest.TestCase):
    """Boundary, negative, and resilience E2E coverage for FA7."""

    def test_t2_fa7_01_ml_worker_idle_vram_unload_and_reload_same_pid(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert py_info.path is not None and worker_info.path is not None

        with TempWorkspace() as ws:
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            env = _v3_env(
                ws,
                reg,
                {
                    "COMFYVIEW_FAILURE_ML_PATH": str(critic_path),
                    "COMFYVIEW_IDLE_UNLOAD_SECS": "1",
                },
            )
            with JsonRpcClient(
                [py_info.path, "-X", "utf8", "-u", worker_info.path, "--idle-unload-secs", "1"],
                cwd=ws.repo_root,
                env=env,
                tracker=ws.tracker,
            ) as client:
                p_init = client.call("ping", timeout=30.0)
                pid1 = int(p_init["pid"])

                st_init = client.call("status", timeout=15.0)
                self.assertEqual(st_init.get("loaded"), [])
                self.assertAlmostEqual(float(st_init.get("idle_unload_secs", 0.0)), 1.0, places=3)

                produce_common = {
                    "suite_dir": str(suite_dir),
                    "critic_path": str(critic_path),
                    "device": "cpu",
                    "no_qwen_reranker": True,
                    "no_ledger": True,
                }
                res1 = client.call(
                    "produce",
                    {"count": 10, "pair_share": 0.5, "seed": 11, **produce_common},
                    timeout=60.0,
                )
                self.assertEqual(len(res1.get("prompts", res1)), 10)

                st_loaded = client.call("status", timeout=15.0)
                self.assertTrue(
                    st_loaded.get("loaded"),
                    f"Expected non-empty loaded list after produce, got {st_loaded!r}",
                )

                # Wait past idle timeout so worker unloads model/VRAM
                unloaded = False
                st_idle: dict[str, Any] = {}
                deadline = time.monotonic() + 8.0
                while time.monotonic() < deadline:
                    time.sleep(0.5)
                    st_idle = client.call("status", timeout=15.0)
                    if st_idle.get("ok") and st_idle.get("loaded") == []:
                        unloaded = True
                        break
                self.assertTrue(
                    unloaded,
                    f"Expected worker to auto-unload after 1s idle timeout; status={st_idle!r}",
                )
                p_idle = client.call("ping", timeout=15.0)
                self.assertEqual(int(p_idle["pid"]), pid1)

                # Subsequent call transparently reloads on the exact same resident PID
                res2 = client.call(
                    "produce",
                    {"count": 10, "pair_share": 0.5, "seed": 22, **produce_common},
                    timeout=60.0,
                )
                self.assertEqual(len(res2.get("prompts", res2)), 10)
                st_after = client.call("status", timeout=15.0)
                self.assertTrue(st_after.get("loaded"))
                p_after = client.call("ping", timeout=15.0)
                self.assertEqual(int(p_after["pid"]), pid1)

    def test_t2_fa7_02_win32_job_object_instant_cancel_zero_zombies(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert py_info.path is not None and worker_info.path is not None

        with TempWorkspace(use_job_object=False, verify_no_zombies=False) as ws:
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)

            env = _v3_env(ws, reg, {"COMFYVIEW_FAILURE_ML_PATH": str(critic_path)})
            tracker = ProcessTracker(use_job_object=IS_WINDOWS)
            job = Win32JobObject(kill_on_close=True) if IS_WINDOWS else None
            try:
                proc = tracker.spawn(
                    [py_info.path, "-X", "utf8", "-u", worker_info.path],
                    cwd=ws.repo_root,
                    env=env,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    bufsize=0,
                    text=False,
                )
                if job is not None:
                    job.assign_process(proc)

                assert proc.stdin is not None and proc.stdout is not None
                # Query ping to ensure worker is initialized and alive
                req_ping = (json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}) + "\n").encode("utf-8")
                proc.stdin.write(req_ping)
                proc.stdin.flush()
                raw_resp = proc.stdout.readline()
                self.assertTrue(raw_resp, "Worker exited before ping response")
                resp = json.loads(raw_resp.decode("utf-8", errors="replace"))
                worker_pid = int(resp["result"]["pid"])
                tracker.track_pid(worker_pid)

                # Start a large produce job and cancel immediately by closing the Win32 Job Object
                req_big = (
                    json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "produce",
                            "params": {
                                "count": 2000,
                                "pair_share": 0.5,
                                "seed": 999,
                                "suite_dir": str(suite_dir),
                                "critic_path": str(critic_path),
                                "device": "cpu",
                                "no_qwen_reranker": True,
                                "no_ledger": True,
                            },
                        }
                    )
                    + "\n"
                ).encode("utf-8")
                proc.stdin.write(req_big)
                proc.stdin.flush()
                time.sleep(0.05)

                if job is not None:
                    job.close()
                    job = None
                else:
                    tracker.terminate_all(timeout=2.0)

                self.assertTrue(
                    wait_for_exit(worker_pid, timeout=3.0),
                    f"Worker PID {worker_pid} survived KILL_ON_JOB_CLOSE",
                )
                tracker.assert_no_zombies(extra_pids=(worker_pid,), timeout=2.0)
            finally:
                if job is not None:
                    job.close()
                for pipe in (proc.stdin, proc.stdout, proc.stderr) if "proc" in locals() else ():
                    if pipe is not None:
                        try:
                            pipe.close()
                        except OSError:
                            pass
                tracker.terminate_all(timeout=2.0)

    def test_t2_fa7_03_non_utf8_stderr_lossy_and_invalid_jsonrpc(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert py_info.path is not None and worker_info.path is not None

        with TempWorkspace() as ws:
            # 1) Invoke the real ml_worker with raw non-UTF8 stdin bytes + malformed JSON and
            #    verify it survives without crashing while ping/status continue responding on same PID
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
                pid1 = int(p1["pid"])
                self.assertGreater(pid1, 0)

                malformed_produce = (
                    json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": None,
                            "method": "produce",
                            "params": {
                                "must": ["__RAW_BAD___bad"],
                                "count": 1,
                                "suite_dir": str(suite_dir),
                                "critic_path": str(critic_path),
                                "device": "cpu",
                                "no_qwen_reranker": True,
                                "no_ledger": True,
                            },
                        },
                        ensure_ascii=False,
                    )
                    .encode("utf-8")
                    .replace(b"__RAW_BAD__", b"\xff\xfe")
                    + b"\n"
                )
                assert client.proc.stdin is not None
                with client._write_lock:
                    client.proc.stdin.write(b"\xff\xfe{not_valid_utf8_or_json}\n")
                    client.proc.stdin.write(malformed_produce)
                    client.proc.stdin.flush()

                # Worker must remain alive and continue serving valid ping/status & JSON-RPC error paths
                p_mid = client.call("ping", timeout=15.0)
                self.assertEqual(int(p_mid["pid"]), pid1)
                st_mid = client.call("status", timeout=15.0)
                self.assertTrue(st_mid.get("ok"))

                # 2) Verify ml_worker handles unknown method and invalid params without crashing
                with self.assertRaises(JsonRpcError) as ctx_m:
                    client.call("nonexistent_method_xyz", timeout=15.0)
                self.assertEqual(ctx_m.exception.code, -32601)

                with self.assertRaises(JsonRpcError) as ctx_p:
                    client.call("produce", {"count": "not_an_int"}, timeout=15.0)
                self.assertEqual(ctx_p.exception.code, -32602)

                with self.assertRaises(JsonRpcError) as ctx_d:
                    client.call(
                        "produce",
                        {
                            "device": "invalid_dev",
                            "suite_dir": str(suite_dir),
                            "critic_path": str(critic_path),
                            "no_qwen_reranker": True,
                            "no_ledger": True,
                        },
                        timeout=15.0,
                    )
                self.assertEqual(ctx_d.exception.code, -32602)

                p2 = client.call("ping", timeout=15.0)
                self.assertEqual(int(p2["pid"]), pid1)

            # 3) Also verify lossy UTF-8 stderr handling on raw 0xFF 0xFE bytes without crashing
            probe_code = (
                "import json, sys\n"
                "for line in sys.stdin:\n"
                "    req = json.loads(line)\n"
                "    sys.stderr.buffer.write(b'binary_err:\\xff\\xfe:tail\\n')\n"
                "    sys.stderr.buffer.flush()\n"
                "    sys.stdout.write(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':{'ok':True}}) + '\\n')\n"
                "    sys.stdout.flush()\n"
            )
            with JsonRpcClient(
                [py_info.path, "-X", "utf8", "-u", "-c", probe_code],
                cwd=ws.repo_root,
                env=_v3_env(ws, reg),
                tracker=ws.tracker,
            ) as raw_client:
                res = raw_client.call("ping", timeout=10.0)
                self.assertEqual(res, {"ok": True})
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline and "binary_err:" not in raw_client.stderr_text():
                    time.sleep(0.05)
                stderr_txt = raw_client.stderr_text()
                self.assertIn("binary_err:", stderr_txt)
                self.assertIn("\ufffd", stderr_txt, "Invalid 0xFF 0xFE bytes must be lossily replaced")

    def test_t2_fa7_04_comfyui_unreachable_node_errors_and_jobs_failed_state(self) -> None:
        reg = TargetRegistry()
        py_info = reg.require("python")
        reg.require("v3-comfy-send")
        assert py_info.path is not None

        with TempWorkspace() as ws:
            env = _v3_env(ws, reg)
            closed_port = alloc_port()
            closed_url = f"http://127.0.0.1:{closed_port}"

            # (a) Closed ephemeral port -> reachable=False, send exits non-zero
            st = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-m", "v3.comfy_send", "status", "--url", closed_url, "--json"],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=20,
                check=False,
            )
            self.assertEqual(st.returncode, 0, st.stderr)
            self.assertFalse(json.loads(st.stdout)["reachable"])

            prompts_file = ws.temp_dir / "prompts.txt"
            prompts_file.write_text("1girl, solo, silver hair\n", encoding="utf-8")
            tpl_file = ws.temp_dir / "tpl.json"
            tpl_file.write_text(
                json.dumps(
                    {
                        "6": {"class_type": "CLIPTextEncode", "inputs": {"text": ""}},
                        "3": {"class_type": "KSampler", "inputs": {"seed": 1, "positive": ["6", 0]}},
                        "9": {"class_type": "SaveImage", "inputs": {"filename_prefix": "out", "images": ["3", 0]}},
                    }
                ),
                encoding="utf-8",
            )
            send_fail = subprocess.run(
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
                    closed_url,
                    "--template",
                    str(tpl_file),
                    "--json",
                ],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=20,
                check=False,
            )
            self.assertNotEqual(send_fail.returncode, 0)

            # (b) + (c) Node errors + traversal subfolder sanitization
            err_port = alloc_port()
            server, recorded = _start_node_error_comfyui(err_port)
            try:
                sd_err = subprocess.run(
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
                        f"http://127.0.0.1:{err_port}",
                        "--template",
                        str(tpl_file),
                        "--subfolder",
                        "auto screening/../../escape/{date}",
                        "--json",
                    ],
                    cwd=str(ws.repo_root),
                    env=env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=20,
                    check=False,
                )
                self.assertEqual(sd_err.returncode, 0, sd_err.stderr)
                res = json.loads(sd_err.stdout)
                self.assertEqual(res["queued"], 0)
                self.assertEqual(res["failed"], 1)
                self.assertTrue(res["errors"])
                prefix = recorded[0]["prompt"]["9"]["inputs"]["filename_prefix"]
                self.assertNotIn("..", prefix)
            finally:
                server.shutdown()
                server.server_close()

            # (d) v3.jobs 'failed' state transition after MAX_ATTEMPTS failures
            jobs_probe = (
                "import json; "
                "from v3 import jobs, store; "
                "con = store.connect(); "
                "jid = jobs.enqueue(con, 'tag', 'k1', {'render': 'k1', 'file': 'missing.png'}); "
                "statuses = []; "
                "\nfor _ in range(jobs.MAX_ATTEMPTS):\n"
                "    claimed = jobs.claim(con, 'tag', 1)\n"
                "    assert len(claimed) == 1, f'expected claim, got {claimed}'\n"
                "    jobs.finish(con, jid, {'error': 'boom'}, ok=False)\n"
                "    row = con.execute('SELECT status, attempts FROM job WHERE id=?', (jid,)).fetchone()\n"
                "    statuses.append({'status': row[0], 'attempts': row[1]})\n"
                "after_claim = jobs.claim(con, 'tag', 1)\n"
                "print(json.dumps({'statuses': statuses, 'after_claim': after_claim}))"
            )
            jp = subprocess.run(
                [str(py_info.path), "-X", "utf8", "-c", jobs_probe],
                cwd=str(ws.repo_root),
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=20,
                check=False,
            )
            self.assertEqual(jp.returncode, 0, jp.stderr)
            jdata = json.loads(jp.stdout)
            self.assertEqual(jdata["after_claim"], [])
            final = jdata["statuses"][-1]
            self.assertEqual(
                final["status"],
                "failed",
                f"Expected job status='failed' after MAX_ATTEMPTS, got {jdata['statuses']!r}",
            )

    def test_t2_fa7_05_rollback_traversal_rejected_and_safety_gate_blocks_regression(self) -> None:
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
            _seed_synthetic_suite(ws, staged_dir, stg_critic)

            # Seed an outside sentinel directory that traversal must not touch
            outside_escape = v3_dir / "escape"
            outside_escape.mkdir(parents=True, exist_ok=True)
            (outside_escape / "best.pt").write_bytes(b"SENTINEL_OUTSIDE")
            (outside_escape / "corpus.json").write_text("{}", encoding="utf-8")

            env = _v3_env(ws, reg)

            for bad_snap in ("../escape", "..\\escape", "prev_missing_999999", "not_prev_prefix"):
                with self.subTest(snapshot=bad_snap):
                    rb = subprocess.run(
                        [
                            str(py_info.path),
                            "-X",
                            "utf8",
                            "-m",
                            "v3.lora_retrain",
                            "rollback",
                            "--snapshot",
                            bad_snap,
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
                    self.assertNotEqual(rb.returncode, 0, f"Invalid snapshot {bad_snap!r} unexpectedly succeeded")

            # Verify offline safety gate blocks regression metrics
            gate_code = (
                "import json, sys; "
                "from v3.lora_retrain import verify_staged; "
                "ok, reasons, sim = verify_staged("
                "sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], "
                "{'keep_nll': {'old': 2.00, 'new': 2.15}, 'dpo': {'skipped': False, 'pref_acc': 0.45}, "
                "'critic': {'old_trash_auc': 0.80, 'new_trash_auc': 0.72, 'old_keep_auc': 0.80, 'new_keep_auc': 0.74}}, "
                "device='cpu', sim_n=4, seed=20261129); "
                "print(json.dumps({'ok': ok, 'reasons': reasons}))"
            )
            gp = subprocess.run(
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
            self.assertEqual(gp.returncode, 0, gp.stderr)
            gjson = json.loads(gp.stdout)
            self.assertFalse(gjson["ok"])
            joined = " | ".join(gjson["reasons"])
            self.assertIn("keep_nll degraded", joined)
            self.assertIn("dpo_pref_acc below threshold", joined)
            self.assertIn("critic_trash_auc dropped", joined)
            self.assertIn("critic_keep_auc dropped", joined)

    def test_t2_fa7_06_on_demand_bootstrap_sha256_offline_import_and_prebundled_bypass(self) -> None:
        """Opaque-box FA7 bootstrap E2E against compiled comfyview-gpui.exe with PATH stripped of Python."""
        reg = TargetRegistry()
        gpui_info = reg.require("gpui-app")
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert gpui_info.path is not None and py_info.path is not None and worker_info.path is not None

        with TempWorkspace() as ws:
            # Copy comfyview-gpui.exe into an isolated portable exe directory so current_exe() is isolated
            exe_dir = ws.temp_dir / "portable_bin"
            exe_dir.mkdir(parents=True, exist_ok=True)
            copied_exe = exe_dir / gpui_info.path.name
            shutil.copy2(gpui_info.path, copied_exe)

            # Build real base_pack.zip (with real ml_worker.py + synthetic taste-free base_suite)
            base_zip = ws.temp_dir / "ai-composer-base-pack.zip"
            with zipfile.ZipFile(base_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("tools/v3/__init__.py", "")
                zf.write(worker_info.path, "tools/v3/ml_worker.py")
                zf.writestr("base_suite/best.pt", b"E2E_TASTE_FREE_BASE_WEIGHTS")
                zf.writestr("base_suite/corpus.json", json.dumps({"vocab": ["<pad>", "1girl", "solo"], "rows": []}))
                zf.writestr(
                    "base_suite/active_meta.json",
                    json.dumps({"mode": "base", "schema_version": 1, "label": "Danbooru Base (Taste-Free)"}),
                )
                zf.writestr("tags/danbooru.csv", "1girl,0,100000,\n")

            # Build real standalone portable runtime_cpu.zip from base Python executable + DLLs + ._pth
            py_exe = Path(py_info.path).resolve()
            py_probe = subprocess.check_output(
                [
                    str(py_exe),
                    "-c",
                    "import json, sys; print(json.dumps({'base_prefix': sys.base_prefix, 'ver': f'{sys.version_info.major}{sys.version_info.minor}'}))",
                ],
                text=True,
                encoding="utf-8",
                timeout=15,
            )
            py_meta = json.loads(py_probe)
            py_base_prefix = Path(py_meta["base_prefix"])
            py_ver = str(py_meta["ver"])
            real_py_exe = py_base_prefix / "python.exe"
            if not real_py_exe.is_file():
                real_py_exe = py_exe
            rt_zip = ws.temp_dir / "ai-composer-runtime-cpu.zip"
            with zipfile.ZipFile(rt_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                zf.write(real_py_exe, "runtime/python.exe")
                for dll_name in (
                    f"python{py_ver}.dll",
                    "python3.dll",
                    "vcruntime140.dll",
                    "vcruntime140_1.dll",
                ):
                    for search_dir in (py_base_prefix, py_exe.parent):
                        cand = search_dir / dll_name
                        if cand.is_file():
                            zf.write(cand, f"runtime/{dll_name}")
                            break
                pth_name = f"python{py_ver}._pth"
                pth_lines = [
                    str(py_base_prefix / "Lib"),
                    str(py_base_prefix / "DLLs"),
                    "../tools",
                    ".",
                ]
                zf.writestr(f"runtime/{pth_name}", "\n".join(pth_lines) + "\n")

            base_bytes = base_zip.read_bytes()
            rt_bytes = rt_zip.read_bytes()
            rt_mid = len(rt_bytes) // 2
            rt_part1 = rt_bytes[:rt_mid]
            rt_part2 = rt_bytes[rt_mid:]

            def _sha256(data: bytes) -> str:
                return hashlib.sha256(data).hexdigest()

            manifest = {
                "version": "0.7.0",
                "base_pack": {
                    "id": "ai-composer-base-pack",
                    "label": "Danbooru Base Model + Tag Dictionary + Worker Scripts",
                    "total_bytes": len(base_bytes),
                    "sha256": _sha256(base_bytes),
                    "shards": [
                        {
                            "file_name": "ai-composer-base-pack.zip",
                            "size_bytes": len(base_bytes),
                            "sha256": _sha256(base_bytes),
                        }
                    ],
                },
                "runtime_cpu": {
                    "id": "ai-composer-runtime-cpu",
                    "label": "Lightweight CPU-Only Runtime",
                    "total_bytes": len(rt_bytes),
                    "sha256": _sha256(rt_bytes),
                    "shards": [
                        {
                            "file_name": "ai-composer-runtime-cpu.zip.001",
                            "size_bytes": len(rt_part1),
                            "sha256": _sha256(rt_part1),
                        },
                        {
                            "file_name": "ai-composer-runtime-cpu.zip.002",
                            "size_bytes": len(rt_part2),
                            "sha256": _sha256(rt_part2),
                        },
                    ],
                },
                "runtime_cuda": {
                    "id": "ai-composer-runtime-cuda",
                    "label": "CUDA GPU + CPU Fallback Runtime",
                    "total_bytes": len(rt_bytes),
                    "sha256": _sha256(rt_bytes),
                    "shards": [
                        {
                            "file_name": "ai-composer-runtime-cpu.zip.001",
                            "size_bytes": len(rt_part1),
                            "sha256": _sha256(rt_part1),
                        },
                        {
                            "file_name": "ai-composer-runtime-cpu.zip.002",
                            "size_bytes": len(rt_part2),
                            "sha256": _sha256(rt_part2),
                        },
                    ],
                },
            }
            manifest_path = ws.temp_dir / "bootstrap_manifest.json"
            manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")

            # Loopback HTTP server simulating GitHub Releases with mutable asset map & hit counter
            routes: dict[str, bytes] = {
                "/ai-composer-base-pack.zip": base_bytes,
                "/ai-composer-runtime-cpu.zip.001": rt_part1,
                "/ai-composer-runtime-cpu.zip.002": rt_part2,
            }
            hits: list[str] = []
            hit_lock = threading.Lock()

            class ReleaseHandler(http.server.BaseHTTPRequestHandler):
                def do_GET(self) -> None:
                    with hit_lock:
                        hits.append(self.path)
                        payload = routes.get(self.path)
                    if payload is None:
                        self.send_response(404)
                        self.send_header("Content-Length", "0")
                        self.end_headers()
                        return
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(payload)))
                    self.end_headers()
                    self.wfile.write(payload)

                def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                    return

            port = alloc_port()
            server = http.server.ThreadingHTTPServer(("127.0.0.1", port), ReleaseHandler)
            threading.Thread(target=server.serve_forever, daemon=True).start()

            def _clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
                env = ws.env()
                # Strip system Python completely from PATH
                if IS_WINDOWS:
                    sys_root = os.environ.get("SystemRoot", r"C:\Windows")
                    env["PATH"] = str(Path(sys_root) / "System32")
                else:
                    env["PATH"] = "/usr/bin:/bin"
                for key in (
                    "COMFYVIEW_PYTHON",
                    "COMFYVIEW_TOOLS_DIR",
                    "COMFYVIEW_BASE_SUITE_DIR",
                    "PYTHONPATH",
                    "PYTHONHOME",
                ):
                    env.pop(key, None)
                env["COMFYVIEW_APP_DATA_DIR"] = str(ws.app_data_dir)
                env["COMFYVIEW_DISABLE_DEV_FALLBACK"] = "1"
                env["COMFYVIEW_RELEASE_BASE_URL"] = f"http://127.0.0.1:{port}"
                env["COMFYVIEW_BOOTSTRAP_MANIFEST_PATH"] = str(manifest_path)
                env["COMFYVIEW_DETECT_NVIDIA"] = "0"
                if extra:
                    env.update(extra)
                return env

            def _has_leftover_partial(root: Path) -> bool:
                if not root.exists():
                    return False
                for p in root.rglob("*"):
                    if p.name.endswith(".part") or p.name.startswith(".staging_"):
                        return True
                return False

            try:
                # 1. Zero-network uninstalled status check (CPU vs CUDA recommendation)
                st_cpu = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env({"COMFYVIEW_DETECT_NVIDIA": "0"}),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st_cpu.returncode, 0, st_cpu.stderr)
                st_cpu_json = json.loads(st_cpu.stdout)
                self.assertFalse(st_cpu_json["ready"])
                self.assertTrue(st_cpu_json["missing_runtime"])
                self.assertTrue(st_cpu_json["missing_base_pack"])
                self.assertEqual(st_cpu_json["recommended_tier"], "cpu")
                self.assertEqual(hits, [], "status inspection must make zero HTTP requests")

                st_cuda = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env({"COMFYVIEW_DETECT_NVIDIA": "1"}),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st_cuda.returncode, 0, st_cuda.stderr)
                self.assertEqual(json.loads(st_cuda.stdout)["recommended_tier"], "cuda")
                self.assertEqual(hits, [])

                # 2. Tampered SHA-256 download rejection + zero leftover .part/staging files
                tampered_base = bytearray(base_bytes)
                tampered_base[12] ^= 0xFF
                routes["/ai-composer-base-pack.zip"] = bytes(tampered_base)
                bad_dl = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "install", "--tier", "cpu", "--target", "appdata", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=60,
                    check=False,
                )
                self.assertNotEqual(bad_dl.returncode, 0, "Tampered download must fail SHA-256 check")
                self.assertIn("SHA-256", bad_dl.stderr)
                self.assertFalse(_has_leftover_partial(ws.app_data_dir / "ai-composer"))
                self.assertFalse((ws.app_data_dir / "ai-composer" / "base_suite").exists())

                # 3. Valid sharded loopback download -> real ml_worker ping health check -> atomic activation
                routes["/ai-composer-base-pack.zip"] = base_bytes
                hits.clear()
                ok_dl = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "install", "--tier", "cpu", "--target", "appdata", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=90,
                    check=False,
                )
                self.assertEqual(ok_dl.returncode, 0, f"Bootstrap failed:\n{ok_dl.stderr}")
                ok_res = json.loads(ok_dl.stdout)
                self.assertFalse(ok_res["already_ready"])
                self.assertTrue(ok_res["health_checked"])
                self.assertIsNotNone(ok_res["worker_pid"])
                self.assertEqual(len(hits), 3, f"Expected 1 base + 2 runtime shard HTTP hits, got {hits!r}")
                self.assertFalse(_has_leftover_partial(ws.app_data_dir / "ai-composer"))

                st_after_dl = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st_after_dl.returncode, 0, st_after_dl.stderr)
                st_after_json = json.loads(st_after_dl.stdout)
                self.assertTrue(st_after_json["ready"])
                self.assertEqual(st_after_json["runtime_provenance"], "portable_app_data")
                self.assertEqual(st_after_json["installed_runtime_tier"], "cpu")

                # 4. Offline .zip import (tampered rejected, valid installs beside exe with 0 HTTP hits)
                hits.clear()
                tampered_zip = ws.temp_dir / "tampered_offline.zip"
                tampered_zip.write_bytes(bytes(tampered_base))
                bad_imp = subprocess.run(
                    [
                        str(copied_exe),
                        "ai-bootstrap",
                        "import",
                        "--target",
                        "portable",
                        "--zip",
                        str(tampered_zip),
                        "--json",
                    ],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=60,
                    check=False,
                )
                self.assertNotEqual(bad_imp.returncode, 0)
                self.assertIn("SHA-256", bad_imp.stderr)
                self.assertFalse(_has_leftover_partial(exe_dir / "ai-composer"))
                self.assertEqual(hits, [], "offline import must make zero HTTP requests")

                ok_imp = subprocess.run(
                    [
                        str(copied_exe),
                        "ai-bootstrap",
                        "import",
                        "--target",
                        "portable",
                        "--zip",
                        str(base_zip),
                        "--zip",
                        str(rt_zip),
                        "--json",
                    ],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=90,
                    check=False,
                )
                self.assertEqual(ok_imp.returncode, 0, f"Offline import failed:\n{ok_imp.stderr}")
                imp_res = json.loads(ok_imp.stdout)
                self.assertTrue(imp_res["health_checked"])
                self.assertEqual(hits, [], "offline import must make zero HTTP requests")
                self.assertFalse(_has_leftover_partial(exe_dir / "ai-composer"))

                # 5. Pre-bundled beside-exe layout takes precedence & bypasses network completely
                st_portable = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st_portable.returncode, 0, st_portable.stderr)
                st_p_json = json.loads(st_portable.stdout)
                self.assertTrue(st_p_json["ready"])
                self.assertEqual(st_p_json["runtime_provenance"], "portable_beside_exe")

                bypass = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "install", "--tier", "cuda", "--target", "appdata", "--json"],
                    cwd=str(ws.temp_dir),
                    env=_clean_env(),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(bypass.returncode, 0, bypass.stderr)
                self.assertTrue(json.loads(bypass.stdout)["already_ready"])
                self.assertEqual(hits, [], "pre-bundled beside-exe install must make zero HTTP requests")
            finally:
                server.shutdown()
                server.server_close()

    def test_t2_fa7_07_midstream_cancel_zero_sample_error_cuda_fallback_and_packaging_guards(self) -> None:
        """Tier 2 negative & boundary matrix: mid-stream cancel leaves zero broken activation,
        zero-sample retrain returns actionable error, read-only base_suite stays immutable under
        simulated CUDA driver fallback, and pack builder / Inno Setup guards pass."""
        from scripts import build_ai_composer_packs as bap

        reg = TargetRegistry()
        gpui_info = reg.require("gpui-app")
        py_info = reg.require("python")
        worker_info = reg.require("ml-worker")
        assert gpui_info.path is not None and py_info.path is not None and worker_info.path is not None

        with TempWorkspace(prefix="t2_fa7_07_") as ws:
            # 1. Mid-stream throttled loopback download aborted mid-transfer -> zero broken activation
            exe_dir = ws.temp_dir / "cancel_bin"
            exe_dir.mkdir(parents=True, exist_ok=True)
            copied_exe = exe_dir / gpui_info.path.name
            shutil.copy2(gpui_info.path, copied_exe)

            big_payload = b"PK\x03\x04" + (b"Z" * 128_000)
            big_sha = hashlib.sha256(big_payload).hexdigest()
            manifest = {
                "version": "0.7.0",
                "base_pack": {
                    "id": "ai-composer-base-pack",
                    "label": "Danbooru Base Model + Tag Dictionary + Worker Scripts",
                    "total_bytes": len(big_payload),
                    "sha256": big_sha,
                    "shards": [
                        {
                            "file_name": "slow-base.zip",
                            "size_bytes": len(big_payload),
                            "sha256": big_sha,
                        }
                    ],
                },
                "runtime_cpu": {
                    "id": "ai-composer-runtime-cpu",
                    "label": "Lightweight CPU-Only Runtime",
                    "total_bytes": len(big_payload),
                    "sha256": big_sha,
                    "shards": [
                        {
                            "file_name": "slow-base.zip",
                            "size_bytes": len(big_payload),
                            "sha256": big_sha,
                        }
                    ],
                },
                "runtime_cuda": {
                    "id": "ai-composer-runtime-cuda",
                    "label": "CUDA GPU + CPU Fallback Runtime",
                    "total_bytes": len(big_payload),
                    "sha256": big_sha,
                    "shards": [
                        {
                            "file_name": "slow-base.zip",
                            "size_bytes": len(big_payload),
                            "sha256": big_sha,
                        }
                    ],
                },
            }
            manifest_path = ws.temp_dir / "slow_manifest.json"
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

            chunk_started = threading.Event()
            stop_serving = threading.Event()

            class SlowHandler(http.server.BaseHTTPRequestHandler):
                def do_GET(self) -> None:
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(big_payload)))
                    self.end_headers()
                    chunk_started.set()
                    pos = 0
                    while pos < len(big_payload) and not stop_serving.is_set():
                        end = min(pos + 4096, len(big_payload))
                        try:
                            self.wfile.write(big_payload[pos:end])
                            self.wfile.flush()
                        except OSError:
                            return
                        pos = end
                        time.sleep(0.05)

                def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                    return

            slow_port = alloc_port()
            slow_server = http.server.ThreadingHTTPServer(("127.0.0.1", slow_port), SlowHandler)
            threading.Thread(target=slow_server.serve_forever, daemon=True).start()
            iso_appdata = ws.root / "cancel_appdata"
            iso_appdata.mkdir(parents=True, exist_ok=True)
            bare_env = bap.build_bare_environment(
                iso_appdata,
                {
                    "COMFYVIEW_RELEASE_BASE_URL": f"http://127.0.0.1:{slow_port}",
                    "COMFYVIEW_BOOTSTRAP_MANIFEST_PATH": str(manifest_path),
                    "COMFYVIEW_DETECT_NVIDIA": "0",
                },
            )
            try:
                dl_proc = ws.spawn(
                    [str(copied_exe), "ai-bootstrap", "install", "--tier", "cpu", "--target", "appdata", "--json"],
                    cwd=ws.temp_dir,
                    env=bare_env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
                self.assertTrue(chunk_started.wait(timeout=15.0), "Throttled download never started")
                time.sleep(0.1)
                ws.tracker.terminate(dl_proc, timeout=5.0)
                stop_serving.set()

                # Interrupted install must NEVER activate base_suite/runtime or report ready=True
                pack_root = iso_appdata / "com.kill9.comfyview" / "ai-composer"
                self.assertFalse((pack_root / "base_suite").exists())
                self.assertFalse((pack_root / "runtime").exists())
                st_after = subprocess.run(
                    [str(copied_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(ws.temp_dir),
                    env=bare_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=30,
                    check=False,
                )
                self.assertEqual(st_after.returncode, 0, st_after.stderr)
                self.assertFalse(json.loads(st_after.stdout)["ready"])
            finally:
                stop_serving.set()
                slow_server.shutdown()
                slow_server.server_close()

            # 2. Zero-sample Retrain & Verify returns actionable error without crashing resident worker
            suite_dir = _v3_data_dir(ws) / "lm_lora_suite"
            critic_path = ws.app_data_dir / "isolated_critic.pt"
            _seed_synthetic_suite(ws, suite_dir, critic_path)
            empty_scan = ws.root / "empty_curated_root"
            empty_scan.mkdir(parents=True, exist_ok=True)
            env = _v3_env(ws, reg, {"COMFYVIEW_FAILURE_ML_PATH": str(critic_path)})
            with JsonRpcClient(
                [py_info.path, "-B", "-X", "utf8", "-u", worker_info.path, "--idle-unload-secs", "0"],
                cwd=ws.temp_dir,
                env=env,
                tracker=ws.tracker,
            ) as client:
                pid1 = int(client.call("ping", timeout=30.0)["pid"])
                with self.assertRaises(JsonRpcError) as err_ctx:
                    client.call(
                        "lora_retrain",
                        {"action": "train", "device": "cpu", "scan_roots": [str(empty_scan)]},
                        timeout=60.0,
                    )
                self.assertTrue(
                    any(
                        kw in str(err_ctx.exception).lower()
                        for kw in ("no ", "empty", "zero", "curated", "sample", "folder", "checked")
                    ),
                    f"Expected actionable zero-sample guidance error, got: {err_ctx.exception}",
                )
                # Resident worker must remain healthy on the exact same PID
                self.assertEqual(int(client.call("ping", timeout=15.0)["pid"]), pid1)

            # 3. Pack builder & Inno Setup .iss + build_windows_installers.ps1 -StageOnly validation
            iss_path = ws.repo_root / "installer" / "comfyview.iss"
            self.assertTrue(iss_path.is_file(), f"Missing {iss_path}")
            iss_text = iss_path.read_text(encoding="utf-8")
            self.assertIn("ComfyView-Setup", iss_text)
            self.assertIn("ComfyView-Full-Offline-Setup", iss_text)
            self.assertIn("PrivilegesRequired=lowest", iss_text)
            self.assertIn("PrivilegesRequiredOverridesAllowed=dialog commandline", iss_text)

            # Verify split_archive_if_needed enforces strictly < 2.0 GiB shards
            split_probe = ws.temp_dir / "shard_probe.zip"
            split_probe.write_bytes(bytes((i * 17) % 256 for i in range(5000)))
            shards = bap.split_archive_if_needed(split_probe, max_bytes=1800)
            self.assertEqual(len(shards), 3)
            self.assertTrue(all(s["size_bytes"] < bap.GITHUB_MAX_ASSET_BYTES for s in shards))

            if IS_WINDOWS:
                ps_script = ws.repo_root / "scripts" / "build_windows_installers.ps1"
                self.assertTrue(ps_script.is_file())
                stage_out = ws.temp_dir / "installer_stage_out"
                ps_proc = subprocess.run(
                    [
                        "powershell",
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        str(ps_script),
                        "-Track",
                        "lightweight",
                        "-Version",
                        "0.7.0",
                        "-ExePath",
                        str(gpui_info.path),
                        "-ReadmePath",
                        str(ws.repo_root / "README.md"),
                        "-OutputDir",
                        str(stage_out),
                        "-StageOnly",
                    ],
                    cwd=str(ws.repo_root),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=60,
                    check=False,
                )
                self.assertEqual(ps_proc.returncode, 0, f"STDOUT={ps_proc.stdout}\nSTDERR={ps_proc.stderr}")
                self.assertTrue((stage_out / "comfyview-gpui-windows-x64.zip").is_file())
