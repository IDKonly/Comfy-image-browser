"""Unit tests for `scripts/build_ai_composer_packs.py` (100% Python 3.12 stdlib + local fixtures)."""

from __future__ import annotations

import hashlib
import json
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))


def _create_verified_fake_base_suite(suite_dir: Path) -> None:
    """Create a minimal verified Taste-Free Base Suite using real `v3.base_suite` invariants."""
    tools_dir = str((REPO_ROOT / "tools").resolve())
    for extra in (
        tools_dir,
        str((REPO_ROOT / "experiments" / "multicast").resolve()),
        str((REPO_ROOT / "experiments" / "autoloop").resolve()),
        str((REPO_ROOT / "experiments" / "py").resolve()),
    ):
        if extra not in sys.path:
            sys.path.insert(0, extra)

    import torch  # type: ignore[import-not-found]
    from v3.base_suite import BASE_ACTIVE_META, BASE_POLICY, _zero_all_loras  # type: ignore[import-not-found]
    from v3.lm import GIVEN, SPECIAL, build_comp_tables  # type: ignore[import-not-found]
    from v3.lora_lm import MultiLoRAGPT  # type: ignore[import-not-found]

    vocab = SPECIAL + GIVEN + ["blue eyes", "silver hair", "smile", "standing", "indoors", "day"]
    corpus = [
        {
            "cast": "solo",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "smile", "standing", "indoors", "day"],
            "steps": [0, 0, 7, 5, 2, 2],
            "split": "danbooru_plan",
        },
        {
            "cast": "pair",
            "rating": "sfw",
            "stage": None,
            "tags": ["silver hair", "blue eyes", "smile", "standing", "indoors", "day"],
            "steps": [0, 0, 7, 5, 2, 2],
            "split": "danbooru_plan",
        },
    ]
    comp_meta = build_comp_tables(vocab, corpus)
    net = MultiLoRAGPT(len(vocab), comp_meta, dim=24, layers=2, heads=2, r=4)
    _zero_all_loras(net)
    suite_dir.mkdir(parents=True, exist_ok=True)
    torch.save(
        {
            "model": net.state_dict(),
            "vocab": vocab,
            "arch": "r8_lora",
            "arch_meta": comp_meta,
            "model_cfg": {"dim": 24, "layers": 2, "heads": 2, "r": 4},
            "mode": "base",
            "schema_version": 1,
        },
        suite_dir / "best.pt",
    )
    (suite_dir / "corpus.json").write_text(
        json.dumps({"vocab": vocab, "comp_meta": comp_meta, "corpus": corpus}),
        encoding="utf-8",
    )
    (suite_dir / "policy.json").write_text(json.dumps(BASE_POLICY), encoding="utf-8")
    (suite_dir / "active_meta.json").write_text(json.dumps(BASE_ACTIVE_META), encoding="utf-8")


class TestBuildAiComposerPacks(unittest.TestCase):
    def test_build_base_pack_excludes_personal_checkpoints_and_rejects_tainted_suite(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_base_") as tmp:
            root = Path(tmp)
            fake_repo = root / "repo"
            tools_v3 = fake_repo / "tools" / "v3"
            (tools_v3 / "kb").mkdir(parents=True)
            (tools_v3 / "out").mkdir(parents=True)
            (tools_v3 / "poc").mkdir(parents=True)
            (tools_v3 / "__pycache__").mkdir(parents=True)

            # Allowed runtime worker scripts + kb metadata
            (tools_v3 / "__init__.py").write_text("", encoding="utf-8")
            (tools_v3 / "ml_worker.py").write_text("# worker\n", encoding="utf-8")
            (tools_v3 / "kb" / "body.json").write_text("{}", encoding="utf-8")

            # Forbidden personal checkpoints & dev/test artifacts
            (tools_v3 / "kb" / "failure_ml.pt").write_bytes(b"AUTHOR_CRITIC")
            (tools_v3 / "kb" / "qwen_reranker.pt").write_bytes(b"AUTHOR_RERANKER")
            (tools_v3 / "out" / "scratch.json").write_text("{}", encoding="utf-8")
            (tools_v3 / "poc" / "demo.py").write_text("pass\n", encoding="utf-8")
            (tools_v3 / "test_v3_self_improve.py").write_text("pass\n", encoding="utf-8")
            (tools_v3 / "lora_retrain.cmd").write_text("@echo off\n", encoding="utf-8")
            (tools_v3 / "__pycache__" / "ml_worker.cpython-312.pyc").write_bytes(b"PYC")

            # Experiments modules: keep .py / .json, exclude .npz and __pycache__
            for sub in ("multicast", "autoloop", "py"):
                d = fake_repo / "experiments" / sub
                (d / "__pycache__").mkdir(parents=True)
                (d / f"mod_{sub}.py").write_text("X = 1\n", encoding="utf-8")
                (d / f"data_{sub}.json").write_text("{}", encoding="utf-8")
                (d / f"huge_{sub}.npz").write_bytes(b"NPZ_DATA")
                (d / "__pycache__" / "x.pyc").write_bytes(b"PYC")

            base_suite_dir = root / "base_suite"
            _create_verified_fake_base_suite(base_suite_dir)
            danbooru_csv = root / "danbooru.csv"
            danbooru_csv.write_text("1girl,0,5000000,\nblue_eyes,0,500000,\n", encoding="utf-8")

            out_dir = root / "out"
            desc = bap.build_base_pack(
                repo_root=fake_repo,
                base_suite_dir=base_suite_dir,
                danbooru_csv=danbooru_csv,
                out_dir=out_dir,
                version="0.7.0",
            )

            self.assertEqual(desc["id"], "ai-composer-base-pack")
            self.assertEqual(len(desc["shards"]), 1)
            zip_path = out_dir / desc["shards"][0]["file_name"]
            self.assertTrue(zip_path.is_file())
            self.assertEqual(desc["sha256"], hashlib.sha256(zip_path.read_bytes()).hexdigest())
            self.assertEqual(desc["total_bytes"], zip_path.stat().st_size)

            with zipfile.ZipFile(zip_path, "r") as zf:
                names = set(zf.namelist())

            self.assertIn("base_suite/best.pt", names)
            self.assertIn("base_suite/corpus.json", names)
            self.assertIn("base_suite/policy.json", names)
            self.assertIn("base_suite/active_meta.json", names)
            self.assertIn("tags/danbooru.csv", names)
            self.assertIn("tools/v3/ml_worker.py", names)
            self.assertIn("tools/v3/kb/body.json", names)
            self.assertIn("experiments/multicast/mod_multicast.py", names)
            self.assertIn("experiments/multicast/data_multicast.json", names)
            self.assertIn("experiments/autoloop/mod_autoloop.py", names)
            self.assertIn("experiments/py/mod_py.py", names)

            # Verify excluded author personal checkpoints and artifacts are completely absent
            for forbidden in (
                "tools/v3/kb/failure_ml.pt",
                "tools/v3/kb/qwen_reranker.pt",
                "tools/v3/out/scratch.json",
                "tools/v3/poc/demo.py",
                "tools/v3/test_v3_self_improve.py",
                "tools/v3/lora_retrain.cmd",
                "experiments/multicast/huge_multicast.npz",
            ):
                self.assertNotIn(forbidden, names)
            self.assertFalse(any("__pycache__" in n or n.endswith(".pyc") for n in names))

            # Tainted base_suite (personal 'keep' split) MUST be rejected by sanitization gate
            tainted_suite = root / "tainted_suite"
            _create_verified_fake_base_suite(tainted_suite)
            corpus_p = tainted_suite / "corpus.json"
            cdata = json.loads(corpus_p.read_text(encoding="utf-8"))
            cdata["corpus"][0]["split"] = "keep"
            corpus_p.write_text(json.dumps(cdata), encoding="utf-8")

            with self.assertRaises(RuntimeError):
                bap.build_base_pack(
                    repo_root=fake_repo,
                    base_suite_dir=tainted_suite,
                    danbooru_csv=danbooru_csv,
                    out_dir=root / "out_tainted",
                    version="0.7.0",
                )

    def test_prune_unused_cuda_dlls_removes_vision_and_signal_keeps_core(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_cuda_") as tmp:
            rt = Path(tmp) / "runtime"
            torch_lib = rt / "Lib" / "site-packages" / "torch" / "lib"
            torch_lib.mkdir(parents=True)

            to_prune = [
                "cufftw64_11.dll",
                "cusolverMg64_11.dll",
                "cudnn_cnn64_9.dll",
                "cudnn_adv64_9.dll",
                "cudnn_engines_precompiled64_9.dll",
                "cudnn_engines_runtime_compiled64_9.dll",
                "cudnn_heuristic64_9.dll",
            ]
            to_keep = [
                "torch_cuda.dll",
                "torch_cpu.dll",
                "c10_cuda.dll",
                "cublas64_12.dll",
                "cublasLt64_12.dll",
                "cudart64_12.dll",
                "curand64_10.dll",
                "cufft64_11.dll",
                "cusparse64_12.dll",
                "cusolver64_11.dll",
            ]
            for fn in to_prune + to_keep:
                (torch_lib / fn).write_bytes(b"DLL")

            removed = bap.prune_unused_cuda_dlls(rt)
            self.assertEqual(len(removed), len(to_prune))
            for fn in to_prune:
                self.assertFalse((torch_lib / fn).exists(), f"{fn} should have been pruned")
            for fn in to_keep:
                self.assertTrue((torch_lib / fn).is_file(), f"{fn} must be preserved")

    def test_verify_vcpp_dlls_and_strict_pth_and_no_scipy_sklearn(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_vcpp_") as tmp:
            rt = Path(tmp) / "runtime"
            rt.mkdir(parents=True)
            (rt / "vcruntime140.dll").write_bytes(b"V1")
            with self.assertRaises(RuntimeError) as ctx:
                bap.verify_vcpp_dlls(rt)
            self.assertIn("msvcp140.dll", str(ctx.exception))
            self.assertIn("concrt140.dll", str(ctx.exception))

            for dll in bap.REQUIRED_VCPP_DLLS:
                (rt / dll).write_bytes(b"DLL")
            found = bap.verify_vcpp_dlls(rt)
            self.assertEqual(len(found), 4)

            pth = bap.write_strict_pth(rt, python_xy="312")
            self.assertEqual(pth.name, "python312._pth")
            pth_lines = [ln.strip() for ln in pth.read_text(encoding="utf-8").splitlines() if ln.strip()]
            self.assertNotIn("import site", pth_lines)
            self.assertIn("../tools", pth_lines)
            self.assertIn("Lib/site-packages", pth_lines)

            # Assert forbidden packages check rejects scipy/sklearn
            site_pkg = rt / "Lib" / "site-packages"
            (site_pkg / "scipy").mkdir(parents=True)
            with self.assertRaises(RuntimeError):
                bap.verify_no_forbidden_packages(rt)

    def test_split_archive_if_needed_reassembly_and_manifest_schema(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_split_") as tmp:
            out = Path(tmp) / "dist"
            out.mkdir(parents=True)
            big = out / "ai-composer-runtime-cuda-v0.7.0.zip"
            payload = bytes((i * 37) % 256 for i in range(10_000))
            big.write_bytes(payload)
            orig_sha = hashlib.sha256(payload).hexdigest()

            shards = bap.split_archive_if_needed(big, max_bytes=3_500)
            self.assertEqual(len(shards), 3)
            self.assertFalse(big.exists(), "Oversized monolith should be replaced by shards")
            self.assertEqual([s["file_name"] for s in shards], [
                "ai-composer-runtime-cuda-v0.7.0.zip.001",
                "ai-composer-runtime-cuda-v0.7.0.zip.002",
                "ai-composer-runtime-cuda-v0.7.0.zip.003",
            ])
            for s in shards:
                self.assertLessEqual(s["size_bytes"], 3_500)
                self.assertLess(s["size_bytes"], bap.GITHUB_MAX_ASSET_BYTES)
            self.assertEqual(sum(s["size_bytes"] for s in shards), len(payload))

            reassembled = Path(tmp) / "reassembled.zip"
            re_sha = bap.reassemble_shards([out / s["file_name"] for s in shards], reassembled)
            self.assertEqual(re_sha, orig_sha)
            self.assertEqual(reassembled.read_bytes(), payload)

            # Build manifest matching ReleasePackManifest verbatim
            dummy_base = {
                "id": "ai-composer-base-pack",
                "label": "Danbooru Base Model + Tag Dictionary + Worker Scripts",
                "total_bytes": 128,
                "sha256": "a" * 64,
                "shards": [{"file_name": "ai-composer-base-pack-v0.7.0.zip", "size_bytes": 128, "sha256": "a" * 64}],
            }
            dummy_cpu = {
                "id": "ai-composer-runtime-cpu",
                "label": "Lightweight CPU-Only Runtime",
                "total_bytes": 256,
                "sha256": "b" * 64,
                "shards": [{"file_name": "ai-composer-runtime-cpu-v0.7.0.zip", "size_bytes": 256, "sha256": "b" * 64}],
            }
            dummy_cuda = {
                "id": "ai-composer-runtime-cuda",
                "label": "CUDA GPU + CPU Fallback Runtime",
                "total_bytes": len(payload),
                "sha256": orig_sha,
                "shards": shards,
            }
            manifest_path = out / "ai-composer-manifest.json"
            manifest = bap.write_manifest(
                out_path=manifest_path,
                version="0.7.0",
                base_pack=dummy_base,
                runtime_cpu=dummy_cpu,
                runtime_cuda=dummy_cuda,
            )
            loaded = json.loads(manifest_path.read_text(encoding="utf-8"))
            self.assertEqual(loaded, manifest)
            self.assertEqual(set(loaded.keys()), {"version", "base_pack", "runtime_cpu", "runtime_cuda"})
            for pack_key in ("base_pack", "runtime_cpu", "runtime_cuda"):
                self.assertEqual(
                    set(loaded[pack_key].keys()),
                    {"id", "label", "total_bytes", "sha256", "shards"},
                )
                for shard in loaded[pack_key]["shards"]:
                    self.assertEqual(set(shard.keys()), {"file_name", "size_bytes", "sha256"})

            # Reject oversized >= 2.0 GiB shard in write_manifest
            oversized_cuda = dict(dummy_cuda)
            oversized_cuda["total_bytes"] = bap.GITHUB_MAX_ASSET_BYTES
            oversized_cuda["shards"] = [
                {
                    "file_name": "too-big.zip",
                    "size_bytes": bap.GITHUB_MAX_ASSET_BYTES,
                    "sha256": "c" * 64,
                }
            ]
            with self.assertRaises(ValueError):
                bap.write_manifest(
                    out_path=out / "bad_manifest.json",
                    version="0.7.0",
                    base_pack=dummy_base,
                    runtime_cpu=dummy_cpu,
                    runtime_cuda=oversized_cuda,
                )

    def test_stage_full_offline_from_sharded_packs(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_stage_") as tmp:
            root = Path(tmp)
            packs_dir = root / "packs"
            packs_dir.mkdir(parents=True)

            base_zip = packs_dir / "ai-composer-base-pack-v0.7.0.zip"
            with zipfile.ZipFile(base_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("base_suite/best.pt", b"BASE_PT")
                zf.writestr("base_suite/corpus.json", "{}")
                zf.writestr("base_suite/policy.json", "{}")
                zf.writestr("base_suite/active_meta.json", '{"mode":"base"}')
                zf.writestr("tools/v3/ml_worker.py", "# worker\n")
                zf.writestr("experiments/multicast/tag_policy.py", "# policy\n")
                zf.writestr("tags/danbooru.csv", "1girl,0,1000,\n")

            rt_zip = packs_dir / "ai-composer-runtime-cuda-v0.7.0.zip"
            incompressible = bytes((i * 73 + 19) % 256 for i in range(4000))
            with zipfile.ZipFile(rt_zip, "w", compression=zipfile.ZIP_STORED) as zf:
                zf.writestr("runtime/python.exe", b"MZ" + incompressible)
                zf.writestr("runtime/python312._pth", "python312.zip\n.\n../tools\n")
                for dll in bap.REQUIRED_VCPP_DLLS:
                    zf.writestr(f"runtime/{dll}", b"DLL" * 200)
            shards = bap.split_archive_if_needed(rt_zip, max_bytes=1200)
            self.assertGreater(len(shards), 1)

            fake_exe = root / "comfyview-gpui.exe"
            fake_exe.write_bytes(b"MZ_FAKE_GPUI")
            fake_readme = root / "README.md"
            fake_readme.write_text("# ComfyView\n", encoding="utf-8")

            stage_out = root / "full_offline_stage"
            meta = bap.stage_full_offline(
                out_dir=stage_out,
                exe_path=fake_exe,
                readme_path=fake_readme,
                base_pack_archives=[base_zip],
                runtime_pack_archives=[packs_dir / s["file_name"] for s in shards],
                runtime_tier="cuda",
                version="0.7.0",
            )

            self.assertTrue((stage_out / "comfyview-gpui.exe").is_file())
            self.assertTrue((stage_out / "README.md").is_file())
            ai_root = stage_out / "ai-composer"
            self.assertTrue((ai_root / "runtime" / "python.exe").is_file())
            self.assertTrue((ai_root / "base_suite" / "best.pt").is_file())
            self.assertTrue((ai_root / "tools" / "v3" / "ml_worker.py").is_file())
            self.assertTrue((ai_root / "experiments" / "multicast" / "tag_policy.py").is_file())
            self.assertTrue((ai_root / "tags" / "danbooru.csv").is_file())
            installed_manifest = json.loads((ai_root / "manifest.json").read_text(encoding="utf-8"))
            self.assertEqual(installed_manifest["version"], "0.7.0")
            self.assertEqual(installed_manifest["runtime_tier"], "cuda")
            self.assertIn("ai-composer-base-pack", installed_manifest["installed_packs"])
            self.assertIn("ai-composer-runtime-cuda", installed_manifest["installed_packs"])
            self.assertEqual(meta["runtime_tier"], "cuda")

    def test_build_runtime_pack_from_local_dir_prunes_cuda_and_verifies_vcpp(self) -> None:
        from scripts import build_ai_composer_packs as bap

        with tempfile.TemporaryDirectory(prefix="test_bap_rt_") as tmp:
            root = Path(tmp)
            src_rt = root / "src_runtime"
            torch_lib = src_rt / "Lib" / "site-packages" / "torch" / "lib"
            torch_lib.mkdir(parents=True)
            (src_rt / "python.exe").write_bytes(b"MZ_PY")
            (torch_lib / "cublas64_12.dll").write_bytes(b"KEEP")
            (torch_lib / "cufft64_11.dll").write_bytes(b"KEEP_STATIC_IMPORT")
            (torch_lib / "cufftw64_11.dll").write_bytes(b"PRUNE")
            (torch_lib / "cudnn_cnn64_9.dll").write_bytes(b"PRUNE")
            vcpp_dir = root / "vcpp"
            vcpp_dir.mkdir(parents=True)
            for dll in bap.REQUIRED_VCPP_DLLS:
                (vcpp_dir / dll).write_bytes(b"VCPP")

            out_dir = root / "out"
            desc = bap.build_runtime_pack(
                tier="cuda",
                out_dir=out_dir,
                version="0.7.0",
                from_runtime_dir=src_rt,
                vcpp_search_dirs=[vcpp_dir],
                skip_smoke=True,
            )
            self.assertEqual(desc["id"], "ai-composer-runtime-cuda")
            self.assertEqual(len(desc["shards"]), 1)
            zip_path = out_dir / desc["shards"][0]["file_name"]
            with zipfile.ZipFile(zip_path, "r") as zf:
                names = set(zf.namelist())
            self.assertIn("runtime/python.exe", names)
            self.assertIn("runtime/python312._pth", names)
            for dll in bap.REQUIRED_VCPP_DLLS:
                self.assertIn(f"runtime/{dll}", names)
            self.assertIn("runtime/Lib/site-packages/torch/lib/cublas64_12.dll", names)
            self.assertIn("runtime/Lib/site-packages/torch/lib/cufft64_11.dll", names)
            self.assertNotIn("runtime/Lib/site-packages/torch/lib/cufftw64_11.dll", names)
            self.assertNotIn("runtime/Lib/site-packages/torch/lib/cudnn_cnn64_9.dll", names)

    def test_inno_setup_definition_and_stage_only_installer_script(self) -> None:
        import os
        import subprocess
        from scripts import build_ai_composer_packs as bap

        iss_path = REPO_ROOT / "installer" / "comfyview.iss"
        self.assertTrue(iss_path.is_file(), f"Missing {iss_path}")
        iss_text = iss_path.read_text(encoding="utf-8")
        for expected in (
            "ComfyView-Setup",
            "ComfyView-Full-Offline-Setup",
            "PrivilegesRequired=lowest",
            "PrivilegesRequiredOverridesAllowed=dialog commandline",
            "DefaultDirName={autopf}",
            "lzma2/ultra64",
            "SolidCompression=yes",
            "DiskSliceSize=1950000000",
        ):
            self.assertIn(expected, iss_text)

        ps_script = REPO_ROOT / "scripts" / "build_windows_installers.ps1"
        self.assertTrue(ps_script.is_file(), f"Missing {ps_script}")

        if os.name == "nt":
            with tempfile.TemporaryDirectory(prefix="test_bap_iss_") as tmp:
                root = Path(tmp)
                fake_exe = root / "comfyview-gpui.exe"
                fake_exe.write_bytes(b"MZ_FAKE_GPUI")
                fake_readme = root / "README.md"
                fake_readme.write_text("# ComfyView\n", encoding="utf-8")
                full_stage = root / "full_stage"
                for rel in (
                    "comfyview-gpui.exe",
                    "README.md",
                    "ai-composer/runtime/python.exe",
                    "ai-composer/base_suite/best.pt",
                    "ai-composer/base_suite/corpus.json",
                    "ai-composer/base_suite/policy.json",
                    "ai-composer/base_suite/active_meta.json",
                    "ai-composer/tools/v3/ml_worker.py",
                    "ai-composer/tags/danbooru.csv",
                    "ai-composer/manifest.json",
                ):
                    p = full_stage / rel
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_bytes(b"DATA")
                for dll in bap.REQUIRED_VCPP_DLLS:
                    (full_stage / "ai-composer" / "runtime" / dll).write_bytes(b"DLL")

                out_dir = root / "installers_out"
                proc = subprocess.run(
                    [
                        "powershell",
                        "-NoProfile",
                        "-ExecutionPolicy",
                        "Bypass",
                        "-File",
                        str(ps_script),
                        "-Track",
                        "all",
                        "-Version",
                        "0.7.0",
                        "-ExePath",
                        str(fake_exe),
                        "-ReadmePath",
                        str(fake_readme),
                        "-FullOfflineStageDir",
                        str(full_stage),
                        "-OutputDir",
                        str(out_dir),
                        "-StageOnly",
                    ],
                    cwd=str(REPO_ROOT),
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    timeout=60,
                    check=False,
                )
                self.assertEqual(proc.returncode, 0, f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}")
                self.assertTrue((out_dir / "comfyview-gpui-windows-x64.zip").is_file())

    def test_base_suite_subprocesses_resolve_relative_paths(self) -> None:
        import subprocess
        from unittest import mock
        from scripts import build_ai_composer_packs as bap

        rel_suite = Path("release-work") / "base_suite"
        rel_csv = Path("README.md")  # Existing relative file on the same drive as cwd
        captured_cmds: list[list[str]] = []

        def fake_run(cmd, **kwargs):
            captured_cmds.append(list(cmd))
            return subprocess.CompletedProcess(cmd, 0, stdout='{"ok": true}', stderr="")

        with mock.patch.object(bap.subprocess, "run", side_effect=fake_run):
            bap._verify_base_suite_subprocess(rel_suite, repo_root=REPO_ROOT, danbooru_csv=rel_csv)
            bap._build_base_suite_subprocess(rel_suite, repo_root=REPO_ROOT, danbooru_csv=rel_csv)

        self.assertEqual(len(captured_cmds), 2)
        verify_cmd, build_cmd = captured_cmds
        self.assertEqual(verify_cmd[verify_cmd.index("--suite") + 1], str(rel_suite.resolve()))
        self.assertEqual(verify_cmd[verify_cmd.index("--danbooru-csv") + 1], str(rel_csv.resolve()))
        self.assertEqual(build_cmd[build_cmd.index("--out") + 1], str(rel_suite.resolve()))
        self.assertEqual(build_cmd[build_cmd.index("--danbooru-csv") + 1], str(rel_csv.resolve()))

    def test_prune_unused_cuda_dlls_protects_statically_imported_pe_dlls(self) -> None:
        import struct
        from scripts import build_ai_composer_packs as bap

        def make_minimal_pe64_with_imports(imported_names: list[str]) -> bytes:
            # DOS header (64 bytes) -> PE header at 0x40
            dos = bytearray(64)
            dos[0:2] = b"MZ"
            struct.pack_into("<I", dos, 0x3C, 0x40)
            # COFF header (24 bytes): signature + machine + num_sections=1 + opt_size=240
            coff = bytearray(24)
            coff[0:4] = b"PE\x00\x00"
            struct.pack_into("<H", coff, 4, 0x8664)
            struct.pack_into("<H", coff, 6, 1)
            struct.pack_into("<H", coff, 20, 240)
            # PE32+ Optional header (240 bytes): DataDirectory[1] (Import Table) at offset 120 -> RVA 0x1000
            opt = bytearray(240)
            struct.pack_into("<H", opt, 0, 0x20B)
            struct.pack_into("<II", opt, 120, 0x1000, 20 * (len(imported_names) + 1))
            # 1 section header (40 bytes): VirtualAddress=0x1000, PointerToRawData=0x200, Size=0x400
            sec = bytearray(40)
            sec[0:6] = b".idata"
            struct.pack_into("<IIII", sec, 8, 0x400, 0x1000, 0x400, 0x200)
            header = dos + coff + opt + sec
            header.extend(b"\x00" * (0x200 - len(header)))
            # Import directory + ASCII DLL names in section body at 0x200 (RVA 0x1000)
            body = bytearray(0x400)
            str_off = 20 * (len(imported_names) + 1)
            for idx, name in enumerate(imported_names):
                raw_name = name.encode("ascii") + b"\x00"
                body[str_off : str_off + len(raw_name)] = raw_name
                struct.pack_into("<IIIII", body, idx * 20, 1, 0, 0, 0x1000 + str_off, 1)
                str_off += len(raw_name)
            return bytes(header + body)

        with tempfile.TemporaryDirectory(prefix="test_bap_pe_guard_") as tmp:
            rt = Path(tmp) / "runtime"
            torch_lib = rt / "Lib" / "site-packages" / "torch" / "lib"
            torch_lib.mkdir(parents=True)

            # torch_cuda.dll statically imports cudnn_cnn64_9.dll, which in turn imports cudnn_adv64_9.dll;
            # cudnn_heuristic64_9.dll is unreferenced and should still be pruned.
            (torch_lib / "torch_cuda.dll").write_bytes(make_minimal_pe64_with_imports(["cudnn_cnn64_9.dll"]))
            (torch_lib / "cudnn_cnn64_9.dll").write_bytes(make_minimal_pe64_with_imports(["cudnn_adv64_9.dll"]))
            (torch_lib / "cudnn_adv64_9.dll").write_bytes(b"TRANSITIVE_DEP")
            (torch_lib / "cudnn_heuristic64_9.dll").write_bytes(b"SAFE_TO_PRUNE")

            removed = bap.prune_unused_cuda_dlls(rt)
            self.assertEqual(removed, ["Lib/site-packages/torch/lib/cudnn_heuristic64_9.dll"])
            self.assertTrue((torch_lib / "cudnn_cnn64_9.dll").is_file())
            self.assertTrue((torch_lib / "cudnn_adv64_9.dll").is_file())
            self.assertFalse((torch_lib / "cudnn_heuristic64_9.dll").exists())


if __name__ == "__main__":
    unittest.main()
