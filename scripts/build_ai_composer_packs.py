"""Reproducible AI Composer runtime & model pack builder, manifest emitter,
Full-Offline stager, and bare-environment smoke runner (100% Python 3.12 stdlib).

Subcommands:
  build-base-pack     Verify (or build) Taste-Free `base_suite` and package `ai-composer-base-pack`.
  build-runtime-pack  Provision isolated Windows x64 Python 3.12 + PyTorch (cpu|cuda) runtime pack.
  write-manifest      Emit `ai-composer-manifest.json` matching `prompt_engine::bootstrap::ReleasePackManifest`.
  stage-full-offline  Assemble Track 2 pre-bundled `Full-Offline` directory layout (+ optional `--smoke-test`).
  smoke-test          Run bare-environment (`PATH`-stripped, external-CWD, read-only) smoke check.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
import os
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile
from pathlib import Path
from typing import Any, Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent

GITHUB_MAX_ASSET_BYTES = 2 * 1024 * 1024 * 1024  # 2,147,483,648 bytes (2.0 GiB)
MAX_ASSET_BYTES = 1_900_000_000  # Safety margin strictly < 2.0 GiB

REQUIRED_VCPP_DLLS: tuple[str, ...] = (
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "msvcp140.dll",
    "concrt140.dll",
)

# Unused heavyweight CUDA vision/signal/solver DLLs never statically imported by `torch_cuda.dll`
# and never invoked by 1D Transformer ops. Note: `cufft64_*.dll`, `cusparse64_*.dll`, and
# `cusolver64_*.dll` are statically imported by `torch_cuda.dll` in PyTorch CUDA wheels and MUST
# be preserved (enforced automatically by PE import-table closure in `prune_unused_cuda_dlls`).
PRUNE_CUDA_DLL_PATTERNS: tuple[str, ...] = (
    "cufftw64_*.dll",
    "cusolverMg64_*.dll",
    "cudnn_cnn*.dll",
    "cudnn_adv*.dll",
    "cudnn_engines_precompiled*.dll",
    "cudnn_engines_runtime_compiled*.dll",
    "cudnn_heuristic*.dll",
)

FORBIDDEN_RUNTIME_PACKAGES: tuple[str, ...] = (
    "scipy",
    "sklearn",
    "scikit_learn",
    "scikit-learn",
)

TOOLS_V3_EXCLUDED_DIRS: frozenset[str] = frozenset({"out", "poc", "__pycache__", "base_suite"})
TOOLS_V3_EXCLUDED_FILES: frozenset[str] = frozenset(
    {
        "failure_ml.pt",
        "qwen_reranker.pt",
        "test_v3_self_improve.py",
    }
)
TOOLS_V3_EXCLUDED_SUFFIXES: tuple[str, ...] = (".pyc", ".pyo", ".cmd", ".pt")

EXPERIMENTS_SUBDIRS: tuple[str, ...] = ("multicast", "autoloop", "py")
EXPERIMENTS_EXCLUDED_DIRS: frozenset[str] = frozenset({"__pycache__", "reports"})
EXPERIMENTS_EXCLUDED_SUFFIXES: tuple[str, ...] = (".pyc", ".pyo", ".npz", ".pt", ".bin")

DEFAULT_EMBED_PYTHON_VERSION = "3.12.9"
DEFAULT_DANBOORU_CSV_URL = (
    "https://raw.githubusercontent.com/DominikDoom/a1111-sd-webui-tagcomplete/main/tags/danbooru.csv"
)

PACK_LABELS: dict[str, str] = {
    "ai-composer-base-pack": "Danbooru Base Model + Tag Dictionary + Worker Scripts",
    "ai-composer-runtime-cpu": "Lightweight CPU-Only Runtime",
    "ai-composer-runtime-cuda": "CUDA GPU + CPU Fallback Runtime",
}


def sha256_file(path: Path) -> str:
    """Stream-hash a file on disk and return lowercase hex SHA-256 digest."""
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def _validate_sha256_hex(digest: str, label: str) -> None:
    if len(digest) != 64 or any(c not in "0123456789abcdefABCDEF" for c in digest):
        raise ValueError(f"Invalid SHA-256 digest for {label}: {digest!r}")


def _write_json_atomic(path: Path, payload: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.{os.getpid()}.tmp")
    tmp.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def _download_file(url: str, dest: Path) -> Path:
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_name(f"{dest.name}.{os.getpid()}.part")
    req = urllib.request.Request(url, headers={"User-Agent": "ComfyView-PackBuilder/1.0"})
    try:
        with urllib.request.urlopen(req, timeout=180) as resp, tmp.open("wb") as out:
            while True:
                chunk = resp.read(256 * 1024)
                if not chunk:
                    break
                out.write(chunk)
        os.replace(tmp, dest)
    except Exception:
        if tmp.exists():
            try:
                tmp.unlink()
            except OSError:
                pass
        raise
    return dest


def _resolve_base_suite_tools_root(repo_root: Path) -> Path:
    cand = repo_root / "tools"
    if (cand / "v3" / "base_suite.py").is_file():
        return cand
    return REPO_ROOT / "tools"


def _v3_pythonpath(repo_root: Path) -> str:
    tools_root = _resolve_base_suite_tools_root(repo_root)
    exp_root = tools_root.parent / "experiments"
    roots = [tools_root]
    for sub in EXPERIMENTS_SUBDIRS:
        sub_dir = exp_root / sub
        if sub_dir.is_dir():
            roots.append(sub_dir)
    return os.pathsep.join(str(p) for p in roots)


def _pe_static_imports(path: Path) -> list[str]:
    """Read static DLL import names from a Windows PE32/PE32+ binary using bounded seeks.

    Returns `[]` for non-PE files or binaries without an import directory.
    """
    try:
        with path.open("rb") as fh:
            dos = fh.read(64)
            if len(dos) < 64 or dos[:2] != b"MZ":
                return []
            pe_off = struct.unpack_from("<I", dos, 0x3C)[0]
            fh.seek(pe_off)
            coff = fh.read(24)
            if len(coff) < 24 or coff[:4] != b"PE\x00\x00":
                return []
            num_sec = struct.unpack_from("<H", coff, 6)[0]
            opt_sz = struct.unpack_from("<H", coff, 20)[0]
            if opt_sz < 120 or num_sec == 0:
                return []
            opt = fh.read(opt_sz)
            if len(opt) < 120:
                return []
            magic = struct.unpack_from("<H", opt, 0)[0]
            # DataDirectory[1] (Import Table) starts at +120 (PE32+, magic 0x20B) or +104 (PE32, 0x10B)
            if magic == 0x20B:
                imp_off = 120
            elif magic == 0x10B:
                imp_off = 104
            else:
                return []
            if len(opt) < imp_off + 8:
                return []
            imp_rva, _imp_sz = struct.unpack_from("<II", opt, imp_off)
            if imp_rva == 0:
                return []

            sec_raw = fh.read(num_sec * 40)
            if len(sec_raw) < num_sec * 40:
                return []
            sections: list[tuple[int, int, int]] = []
            for i in range(num_sec):
                vsz, vrva, rsz, rptr = struct.unpack_from("<IIII", sec_raw, i * 40 + 8)
                span = max(vsz, rsz)
                if span > 0:
                    sections.append((vrva, span, rptr))

            def _rva_to_file_offset(rva: int) -> int | None:
                for vrva, span, rptr in sections:
                    if vrva <= rva < vrva + span:
                        return rptr + (rva - vrva)
                return None

            dir_off = _rva_to_file_offset(imp_rva)
            if dir_off is None:
                return []

            imports: list[str] = []
            idx = 0
            while idx < 4096:
                fh.seek(dir_off + idx * 20)
                desc = fh.read(20)
                if len(desc) < 20:
                    break
                orig_thunk, _ts, _fwd, name_rva, first_thunk = struct.unpack("<IIIII", desc)
                if orig_thunk == 0 and name_rva == 0 and first_thunk == 0:
                    break
                if name_rva != 0:
                    noff = _rva_to_file_offset(name_rva)
                    if noff is not None:
                        fh.seek(noff)
                        raw = fh.read(260)
                        nul = raw.find(b"\x00")
                        name = raw[: nul if nul >= 0 else len(raw)].decode("ascii", errors="replace").strip()
                        if name:
                            imports.append(name)
                idx += 1
            return imports
    except OSError:
        return []


def prune_unused_cuda_dlls(runtime_dir: Path) -> list[str]:
    """Remove unused heavyweight CUDA DLLs under `runtime_dir` while preserving PE static imports."""
    removed: list[str] = []
    if not runtime_dir.is_dir():
        return removed

    all_dlls = sorted(runtime_dir.rglob("*.dll"))
    candidates: dict[str, list[Path]] = {}
    kept_paths: list[Path] = []
    for path in all_dlls:
        low = path.name.lower()
        if any(fnmatch.fnmatch(low, pat.lower()) for pat in PRUNE_CUDA_DLL_PATTERNS):
            candidates.setdefault(low, []).append(path)
        else:
            kept_paths.append(path)

    # Protect any candidate DLL that is transitively statically imported by a kept DLL.
    protected: set[str] = set()
    scan_queue: list[Path] = list(kept_paths)
    while scan_queue:
        cur = scan_queue.pop()
        for imp in _pe_static_imports(cur):
            il = imp.lower()
            if il in candidates and il not in protected:
                protected.add(il)
                scan_queue.extend(candidates[il])

    for low in sorted(candidates):
        if low in protected:
            continue
        for path in candidates[low]:
            rel = path.relative_to(runtime_dir).as_posix()
            path.unlink()
            removed.append(rel)
    return removed


def verify_vcpp_dlls(runtime_dir: Path) -> list[Path]:
    """Assert all required Microsoft Visual C++ Redistributable DLLs exist in `runtime_dir`."""
    found: list[Path] = []
    missing: list[str] = []
    for dll_name in REQUIRED_VCPP_DLLS:
        cand = runtime_dir / dll_name
        if cand.is_file() and cand.stat().st_size > 0:
            found.append(cand)
        else:
            missing.append(dll_name)
    if missing:
        raise RuntimeError(
            f"Missing required Microsoft Visual C++ Redistributable DLL(s) in {runtime_dir}: "
            f"{', '.join(missing)}"
        )
    return found


def bundle_vcpp_dlls(
    runtime_dir: Path,
    search_dirs: Sequence[Path] | None = None,
) -> list[Path]:
    """Copy missing VC++ Redistributable DLLs into `runtime_dir` and verify all 4 are present."""
    candidates: list[Path] = []
    if search_dirs:
        candidates.extend(Path(d) for d in search_dirs)
    candidates.append(Path(sys.base_prefix))
    candidates.append(Path(sys.executable).resolve().parent)
    if os.name == "nt":
        sys_root = Path(os.environ.get("SystemRoot", r"C:\Windows"))
        candidates.append(sys_root / "System32")

    runtime_dir.mkdir(parents=True, exist_ok=True)
    for dll_name in REQUIRED_VCPP_DLLS:
        dst = runtime_dir / dll_name
        if dst.is_file() and dst.stat().st_size > 0:
            continue
        for sdir in candidates:
            src = sdir / dll_name
            if src.is_file() and src.stat().st_size > 0:
                shutil.copy2(src, dst)
                break
    return verify_vcpp_dlls(runtime_dir)


def write_strict_pth(
    runtime_dir: Path,
    python_xy: str = "312",
    extra_paths: Sequence[str] = (),
) -> Path:
    """Write strict site-isolated `python{xy}._pth` disabling user site & host `PYTHONPATH`."""
    runtime_dir.mkdir(parents=True, exist_ok=True)
    pth_path = runtime_dir / f"python{python_xy}._pth"
    lines: list[str] = [
        f"python{python_xy}.zip",
        ".",
        "Lib/site-packages",
        "../tools",
        "../experiments/multicast",
        "../experiments/autoloop",
        "../experiments/py",
    ]
    for item in extra_paths:
        text = str(item).strip()
        if text and text not in lines:
            lines.append(text)
    # Intentionally omit `import site` so Python stays strictly site-isolated (no user site-packages
    # and zero contamination from global host Python / PYTHONPATH).
    pth_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return pth_path


def verify_no_forbidden_packages(runtime_dir: Path) -> None:
    """Assert zero `scipy` or `scikit-learn` packages exist inside the staged portable runtime."""
    site_packages = runtime_dir / "Lib" / "site-packages"
    if not site_packages.is_dir():
        return
    found: list[str] = []
    for entry in sorted(site_packages.iterdir()):
        low = entry.name.lower()
        for bad in FORBIDDEN_RUNTIME_PACKAGES:
            if low == bad or low.startswith(f"{bad}-") or low.startswith(f"{bad}."):
                found.append(entry.name)
                break
    if found:
        raise RuntimeError(
            f"Forbidden runtime package(s) detected in {site_packages}: {', '.join(found)}"
        )


def split_archive_if_needed(
    archive_path: Path,
    max_bytes: int = MAX_ASSET_BYTES,
    *,
    keep_original: bool = False,
) -> list[dict[str, Any]]:
    """Split `archive_path` into `.001`, `.002`, ... shards whenever size exceeds `max_bytes`.

    Returns shard descriptor dicts matching `prompt_engine::bootstrap::PackShard`:
    `{"file_name": str, "size_bytes": int, "sha256": str}`.
    """
    if max_bytes <= 0 or max_bytes >= GITHUB_MAX_ASSET_BYTES:
        raise ValueError(
            f"max_bytes ({max_bytes}) must be > 0 and strictly < {GITHUB_MAX_ASSET_BYTES} (2.0 GiB)"
        )
    if not archive_path.is_file():
        raise FileNotFoundError(f"Archive does not exist: {archive_path}")

    total_size = archive_path.stat().st_size
    if total_size <= max_bytes:
        return [
            {
                "file_name": archive_path.name,
                "size_bytes": total_size,
                "sha256": sha256_file(archive_path),
            }
        ]

    shards: list[dict[str, Any]] = []
    part_idx = 1
    with archive_path.open("rb") as src:
        while True:
            remaining = max_bytes
            first_chunk = src.read(min(1024 * 1024, remaining))
            if not first_chunk:
                break
            shard_path = archive_path.with_name(f"{archive_path.name}.{part_idx:03d}")
            h = hashlib.sha256()
            written = 0
            with shard_path.open("wb") as dst:
                dst.write(first_chunk)
                h.update(first_chunk)
                written += len(first_chunk)
                remaining -= len(first_chunk)
                while remaining > 0:
                    chunk = src.read(min(1024 * 1024, remaining))
                    if not chunk:
                        break
                    dst.write(chunk)
                    h.update(chunk)
                    written += len(chunk)
                    remaining -= len(chunk)
            assert written < GITHUB_MAX_ASSET_BYTES
            shards.append(
                {
                    "file_name": shard_path.name,
                    "size_bytes": written,
                    "sha256": h.hexdigest(),
                }
            )
            part_idx += 1

    if not keep_original:
        archive_path.unlink()
    return shards


def reassemble_shards(shard_paths: Sequence[Path], out_path: Path) -> str:
    """Concatenate ordered shard files into `out_path` and return lowercase hex SHA-256."""
    out_path.parent.mkdir(parents=True, exist_ok=True)
    h = hashlib.sha256()
    with out_path.open("wb") as dst:
        for sp in shard_paths:
            with Path(sp).open("rb") as src:
                while True:
                    chunk = src.read(1024 * 1024)
                    if not chunk:
                        break
                    dst.write(chunk)
                    h.update(chunk)
    return h.hexdigest()


def _verify_base_suite_subprocess(
    base_suite_dir: Path,
    *,
    repo_root: Path,
    danbooru_csv: Path | None = None,
    python_exe: str | None = None,
) -> dict[str, Any]:
    py = python_exe or sys.executable
    cmd = [py, "-B", "-X", "utf8", "-m", "v3.base_suite", "verify", "--suite", str(base_suite_dir.resolve())]
    if danbooru_csv is not None and danbooru_csv.is_file():
        cmd.extend(["--danbooru-csv", str(danbooru_csv.resolve())])
    env = os.environ.copy()
    env["PYTHONPATH"] = _v3_pythonpath(repo_root)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"
    proc = subprocess.run(
        cmd,
        cwd=str(_resolve_base_suite_tools_root(repo_root)),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=180,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"v3.base_suite verify failed (rc={proc.returncode}):\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return json.loads(proc.stdout)


def _build_base_suite_subprocess(
    base_suite_dir: Path,
    *,
    repo_root: Path,
    danbooru_csv: Path | None = None,
    pool_path: Path | None = None,
    device: str = "auto",
    epochs: int = 12,
    python_exe: str | None = None,
) -> dict[str, Any]:
    py = python_exe or sys.executable
    cmd = [
        py,
        "-B",
        "-X",
        "utf8",
        "-m",
        "v3.base_suite",
        "build",
        "--out",
        str(base_suite_dir.resolve()),
        "--device",
        device,
        "--epochs",
        str(epochs),
    ]
    if pool_path is not None:
        cmd.extend(["--pool", str(pool_path.resolve())])
    if danbooru_csv is not None and danbooru_csv.is_file():
        cmd.extend(["--danbooru-csv", str(danbooru_csv.resolve())])
    env = os.environ.copy()
    env["PYTHONPATH"] = _v3_pythonpath(repo_root)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"
    proc = subprocess.run(
        cmd,
        cwd=str(_resolve_base_suite_tools_root(repo_root)),
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=3600,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"v3.base_suite build failed (rc={proc.returncode}):\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return json.loads(proc.stdout)


def _add_file_deterministic(zf: zipfile.ZipFile, src: Path, arcname: str) -> None:
    info = zipfile.ZipInfo(filename=arcname, date_time=(2026, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    with src.open("rb") as fh:
        zf.writestr(info, fh.read(), compress_type=zipfile.ZIP_DEFLATED)


def build_base_pack(
    *,
    repo_root: Path,
    base_suite_dir: Path,
    danbooru_csv: Path,
    out_dir: Path,
    version: str,
    build_base: bool = False,
    pool_path: Path | None = None,
    device: str = "auto",
    epochs: int = 12,
    max_asset_bytes: int = MAX_ASSET_BYTES,
    python_exe: str | None = None,
) -> dict[str, Any]:
    """Verify (or build) Taste-Free `base_suite` and emit `ai-composer-base-pack-v{version}.zip`."""
    if not danbooru_csv.is_file():
        raise FileNotFoundError(f"danbooru.csv not found: {danbooru_csv}")

    if build_base:
        _build_base_suite_subprocess(
            base_suite_dir,
            repo_root=repo_root,
            danbooru_csv=danbooru_csv,
            pool_path=pool_path,
            device=device,
            epochs=epochs,
            python_exe=python_exe,
        )

    _verify_base_suite_subprocess(
        base_suite_dir,
        repo_root=repo_root,
        danbooru_csv=danbooru_csv,
        python_exe=python_exe,
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    zip_path = out_dir / f"ai-composer-base-pack-v{version}.zip"
    if zip_path.exists():
        zip_path.unlink()

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as zf:
        # 1. Immutable verified base_suite/
        for fname in ("best.pt", "corpus.json", "policy.json", "active_meta.json"):
            src = base_suite_dir / fname
            if not src.is_file():
                raise FileNotFoundError(f"Missing verified base_suite file: {src}")
            _add_file_deterministic(zf, src, f"base_suite/{fname}")

        # 2. Bundled offline tags/danbooru.csv
        _add_file_deterministic(zf, danbooru_csv, "tags/danbooru.csv")

        # 3. tools/v3/ excluding author personal checkpoints, out/, poc/, tests, __pycache__, *.cmd
        tools_v3 = repo_root / "tools" / "v3"
        if not tools_v3.is_dir():
            raise FileNotFoundError(f"Missing tools/v3 directory: {tools_v3}")
        for dirpath, dirnames, filenames in os.walk(tools_v3):
            dirnames[:] = sorted(d for d in dirnames if d not in TOOLS_V3_EXCLUDED_DIRS)
            cur = Path(dirpath)
            for fn in sorted(filenames):
                low = fn.lower()
                if fn in TOOLS_V3_EXCLUDED_FILES or any(
                    low.endswith(suf) for suf in TOOLS_V3_EXCLUDED_SUFFIXES
                ):
                    continue
                src = cur / fn
                rel = src.relative_to(repo_root).as_posix()
                _add_file_deterministic(zf, src, rel)

        # 4. Required runtime experiments/{multicast,autoloop,py} excluding *.npz & __pycache__
        for sub in EXPERIMENTS_SUBDIRS:
            exp_sub = repo_root / "experiments" / sub
            if not exp_sub.is_dir():
                continue
            for dirpath, dirnames, filenames in os.walk(exp_sub):
                dirnames[:] = sorted(d for d in dirnames if d not in EXPERIMENTS_EXCLUDED_DIRS)
                cur = Path(dirpath)
                for fn in sorted(filenames):
                    low = fn.lower()
                    if any(low.endswith(suf) for suf in EXPERIMENTS_EXCLUDED_SUFFIXES):
                        continue
                    src = cur / fn
                    rel = src.relative_to(repo_root).as_posix()
                    _add_file_deterministic(zf, src, rel)

    total_bytes = zip_path.stat().st_size
    combined_sha = sha256_file(zip_path)
    shards = split_archive_if_needed(zip_path, max_bytes=max_asset_bytes)

    return {
        "id": "ai-composer-base-pack",
        "label": PACK_LABELS["ai-composer-base-pack"],
        "total_bytes": total_bytes,
        "sha256": combined_sha,
        "shards": shards,
    }


def _provision_embeddable_windows_runtime(
    runtime_dir: Path,
    *,
    tier: str,
    python_version: str = DEFAULT_EMBED_PYTHON_VERSION,
    cuda_index_url: str = "https://download.pytorch.org/whl/cu121",
    cpu_index_url: str = "https://download.pytorch.org/whl/cpu",
) -> None:
    """Provision an isolated Windows x64 Python 3.12 embeddable runtime with torch + deps."""
    if runtime_dir.exists():
        shutil.rmtree(runtime_dir)
    runtime_dir.mkdir(parents=True, exist_ok=True)

    parts = python_version.split(".")
    py_xy = f"{parts[0]}{parts[1]}"
    embed_url = f"https://www.python.org/ftp/python/{python_version}/python-{python_version}-embed-amd64.zip"
    get_pip_url = "https://bootstrap.pypa.io/get-pip.py"

    with tempfile.TemporaryDirectory(prefix="comfy_embed_dl_") as dl_tmp:
        dl_root = Path(dl_tmp)
        embed_zip = _download_file(embed_url, dl_root / f"python-{python_version}-embed-amd64.zip")
        with zipfile.ZipFile(embed_zip, "r") as zf:
            zf.extractall(runtime_dir)

        pth_file = runtime_dir / f"python{py_xy}._pth"
        # Temporarily enable `import site` solely so pip can bootstrap & install into Lib/site-packages.
        pth_file.write_text(
            f"python{py_xy}.zip\n.\nLib/site-packages\nimport site\n",
            encoding="utf-8",
        )
        get_pip = _download_file(get_pip_url, dl_root / "get-pip.py")
        embed_py = runtime_dir / "python.exe"
        clean_env = os.environ.copy()
        clean_env["PYTHONNOUSERSITE"] = "1"
        clean_env["PYTHONDONTWRITEBYTECODE"] = "1"
        clean_env["PYTHONUTF8"] = "1"
        for k in ("PYTHONPATH", "PYTHONHOME"):
            clean_env.pop(k, None)

        subprocess.run(
            [str(embed_py), str(get_pip), "--no-warn-script-location"],
            cwd=str(runtime_dir),
            env=clean_env,
            check=True,
        )

        torch_index = cuda_index_url if tier == "cuda" else cpu_index_url
        subprocess.run(
            [
                str(embed_py),
                "-m",
                "pip",
                "install",
                "--no-cache-dir",
                "--no-warn-script-location",
                "--index-url",
                torch_index,
                "torch",
            ],
            cwd=str(runtime_dir),
            env=clean_env,
            check=True,
        )
        subprocess.run(
            [
                str(embed_py),
                "-m",
                "pip",
                "install",
                "--no-cache-dir",
                "--no-warn-script-location",
                "numpy",
                "safetensors",
                "tokenizers",
            ],
            cwd=str(runtime_dir),
            env=clean_env,
            check=True,
        )

        # Strip pip/setuptools/wheel & __pycache__ after installation to minimize pack size
        site_pkg = runtime_dir / "Lib" / "site-packages"
        for removable in ("pip", "setuptools", "wheel", "_distutils_hack"):
            for match in list(site_pkg.glob(f"{removable}*")):
                if match.is_dir():
                    shutil.rmtree(match, ignore_errors=True)
                elif match.is_file():
                    match.unlink(missing_ok=True)
        for cache_dir in list(runtime_dir.rglob("__pycache__")):
            shutil.rmtree(cache_dir, ignore_errors=True)
        for pyc in list(runtime_dir.rglob("*.pyc")):
            pyc.unlink(missing_ok=True)


def build_runtime_pack(
    *,
    tier: str,
    out_dir: Path,
    version: str,
    from_runtime_dir: Path | None = None,
    python_version: str = DEFAULT_EMBED_PYTHON_VERSION,
    vcpp_search_dirs: Sequence[Path] | None = None,
    extra_pth_entries: Sequence[str] = (),
    max_asset_bytes: int = MAX_ASSET_BYTES,
    smoke_base_pack_dir: Path | None = None,
    smoke_exe_path: Path | None = None,
    skip_smoke: bool = False,
) -> dict[str, Any]:
    """Provision/validate an isolated Windows x64 Python 3.12 runtime pack and emit `< 2.0 GiB` zip/shards."""
    tier_norm = tier.strip().lower()
    if tier_norm not in ("cpu", "cuda"):
        raise ValueError(f"Unsupported runtime tier: {tier!r} (expected cpu or cuda)")

    parts = python_version.split(".")
    py_xy = f"{parts[0]}{parts[1]}"

    with tempfile.TemporaryDirectory(prefix=f"comfy_rt_{tier_norm}_") as stage_tmp:
        stage_root = Path(stage_tmp)
        runtime_dir = stage_root / "runtime"
        if from_runtime_dir is not None:
            if not from_runtime_dir.is_dir():
                raise FileNotFoundError(f"Source runtime dir does not exist: {from_runtime_dir}")
            shutil.copytree(
                from_runtime_dir,
                runtime_dir,
                ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyo"),
            )
        else:
            _provision_embeddable_windows_runtime(
                runtime_dir,
                tier=tier_norm,
                python_version=python_version,
            )

        bundle_vcpp_dlls(runtime_dir, search_dirs=vcpp_search_dirs)
        write_strict_pth(runtime_dir, python_xy=py_xy, extra_paths=extra_pth_entries)
        verify_no_forbidden_packages(runtime_dir)

        if tier_norm == "cuda":
            prune_unused_cuda_dlls(runtime_dir)

        if not skip_smoke and smoke_base_pack_dir is not None:
            smoke_install = stage_root / "smoke_install"
            ai_dir = smoke_install / "ai-composer"
            shutil.copytree(smoke_base_pack_dir, ai_dir)
            shutil.copytree(runtime_dir, ai_dir / "runtime")
            if smoke_exe_path is not None and smoke_exe_path.is_file():
                shutil.copy2(smoke_exe_path, smoke_install / smoke_exe_path.name)
            run_bare_smoke_test(
                smoke_install,
                check_bootstrap_cli=(smoke_exe_path is not None and smoke_exe_path.is_file()),
                readonly=False,
                device="cpu" if tier_norm == "cpu" else "auto",
            )

        out_dir.mkdir(parents=True, exist_ok=True)
        pack_id = f"ai-composer-runtime-{tier_norm}"
        zip_path = out_dir / f"{pack_id}-v{version}.zip"
        if zip_path.exists():
            zip_path.unlink()

        with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as zf:
            for dirpath, dirnames, filenames in os.walk(runtime_dir):
                dirnames[:] = sorted(d for d in dirnames if d != "__pycache__")
                cur = Path(dirpath)
                for fn in sorted(filenames):
                    if fn.lower().endswith((".pyc", ".pyo")):
                        continue
                    src = cur / fn
                    rel = Path("runtime") / src.relative_to(runtime_dir)
                    _add_file_deterministic(zf, src, rel.as_posix())

    total_bytes = zip_path.stat().st_size
    combined_sha = sha256_file(zip_path)
    shards = split_archive_if_needed(zip_path, max_bytes=max_asset_bytes)

    return {
        "id": pack_id,
        "label": PACK_LABELS[pack_id],
        "total_bytes": total_bytes,
        "sha256": combined_sha,
        "shards": shards,
    }


def _validate_pack_descriptor(desc: dict[str, Any], expected_id: str) -> dict[str, Any]:
    required_keys = {"id", "label", "total_bytes", "sha256", "shards"}
    missing = required_keys - set(desc.keys())
    if missing:
        raise ValueError(f"Pack descriptor {expected_id!r} missing keys: {sorted(missing)}")
    if desc["id"] != expected_id:
        raise ValueError(f"Expected pack id {expected_id!r}, got {desc['id']!r}")
    _validate_sha256_hex(str(desc["sha256"]), expected_id)
    shards = desc["shards"]
    if not isinstance(shards, list) or not shards:
        raise ValueError(f"Pack {expected_id!r} must have at least one shard")

    normalized_shards: list[dict[str, Any]] = []
    shard_sum = 0
    for shard in shards:
        fname = str(shard["file_name"]).strip()
        size = int(shard["size_bytes"])
        sha = str(shard["sha256"]).strip().lower()
        if not fname:
            raise ValueError(f"Empty shard file_name in {expected_id!r}")
        if size <= 0:
            raise ValueError(f"Shard {fname!r} has non-positive size_bytes={size}")
        if size >= GITHUB_MAX_ASSET_BYTES:
            raise ValueError(
                f"Shard {fname!r} size {size} exceeds GitHub Releases 2.0 GiB limit ({GITHUB_MAX_ASSET_BYTES})"
            )
        _validate_sha256_hex(sha, fname)
        shard_sum += size
        normalized_shards.append({"file_name": fname, "size_bytes": size, "sha256": sha})

    total_bytes = int(desc["total_bytes"])
    if total_bytes != shard_sum:
        raise ValueError(
            f"Pack {expected_id!r} total_bytes ({total_bytes}) != sum of shard sizes ({shard_sum})"
        )

    return {
        "id": str(desc["id"]),
        "label": str(desc["label"]),
        "total_bytes": total_bytes,
        "sha256": str(desc["sha256"]).strip().lower(),
        "shards": normalized_shards,
    }


def write_manifest(
    *,
    out_path: Path,
    version: str,
    base_pack: dict[str, Any],
    runtime_cpu: dict[str, Any],
    runtime_cuda: dict[str, Any],
) -> dict[str, Any]:
    """Emit `ai-composer-manifest.json` matching `prompt_engine::bootstrap::ReleasePackManifest` verbatim."""
    manifest = {
        "version": str(version).strip().lstrip("v"),
        "base_pack": _validate_pack_descriptor(base_pack, "ai-composer-base-pack"),
        "runtime_cpu": _validate_pack_descriptor(runtime_cpu, "ai-composer-runtime-cpu"),
        "runtime_cuda": _validate_pack_descriptor(runtime_cuda, "ai-composer-runtime-cuda"),
    }
    _write_json_atomic(out_path, manifest)
    return manifest


def _extract_archives_to_dir(archives: Sequence[Path], dest_dir: Path) -> None:
    paths = [Path(p) for p in archives]
    if not paths:
        raise ValueError("No archives provided for extraction")
    if len(paths) == 1 and paths[0].suffix.lower() == ".zip":
        with zipfile.ZipFile(paths[0], "r") as zf:
            zf.extractall(dest_dir)
        return

    with tempfile.TemporaryDirectory(prefix="comfy_reasm_") as tmp:
        combined = Path(tmp) / "combined.zip"
        reassemble_shards(paths, combined)
        with zipfile.ZipFile(combined, "r") as zf:
            zf.extractall(dest_dir)


def stage_full_offline(
    *,
    out_dir: Path,
    exe_path: Path,
    readme_path: Path,
    base_pack_archives: Sequence[Path],
    runtime_pack_archives: Sequence[Path],
    runtime_tier: str,
    version: str,
    run_smoke: bool = False,
) -> dict[str, Any]:
    """Assemble Track 2 pre-bundled `Full-Offline` layout and optionally smoke-test it."""
    tier_norm = runtime_tier.strip().lower()
    if tier_norm not in ("cpu", "cuda"):
        raise ValueError(f"Unsupported runtime_tier: {runtime_tier!r}")
    if not exe_path.is_file():
        raise FileNotFoundError(f"Executable not found: {exe_path}")
    if not readme_path.is_file():
        raise FileNotFoundError(f"README.md not found: {readme_path}")

    if out_dir.exists():
        _make_tree_writable(out_dir)
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    shutil.copy2(exe_path, out_dir / exe_path.name)
    shutil.copy2(readme_path, out_dir / "README.md")

    ai_root = out_dir / "ai-composer"
    ai_root.mkdir(parents=True, exist_ok=True)
    _extract_archives_to_dir(base_pack_archives, ai_root)
    _extract_archives_to_dir(runtime_pack_archives, ai_root)

    # Verify required Track 2 pre-bundled subdirectories exist
    for required_rel in (
        "runtime/python.exe",
        "base_suite/best.pt",
        "base_suite/corpus.json",
        "base_suite/policy.json",
        "base_suite/active_meta.json",
        "tools/v3/ml_worker.py",
        "tags/danbooru.csv",
    ):
        if not (ai_root / required_rel).is_file():
            raise RuntimeError(f"Staged Full-Offline layout missing required file: ai-composer/{required_rel}")

    verify_vcpp_dlls(ai_root / "runtime")
    verify_no_forbidden_packages(ai_root / "runtime")

    installed_manifest = {
        "version": str(version).strip().lstrip("v"),
        "runtime_tier": tier_norm,
        "installed_packs": [
            "ai-composer-base-pack",
            f"ai-composer-runtime-{tier_norm}",
        ],
        "installed_at_unix": int(time.time()),
    }
    _write_json_atomic(ai_root / "manifest.json", installed_manifest)

    smoke_report: dict[str, Any] | None = None
    if run_smoke:
        smoke_report = run_bare_smoke_test(
            out_dir,
            check_bootstrap_cli=True,
            readonly=True,
            device="cpu" if tier_norm == "cpu" else "auto",
        )

    return {
        "out_dir": str(out_dir.resolve()),
        "version": installed_manifest["version"],
        "runtime_tier": tier_norm,
        "manifest": installed_manifest,
        "smoke": smoke_report,
    }


def _snapshot_tree(root: Path) -> dict[str, tuple[int, int]]:
    snap: dict[str, tuple[int, int]] = {}
    for dirpath, _, filenames in os.walk(root):
        for fn in filenames:
            p = Path(dirpath) / fn
            st = p.stat()
            snap[p.relative_to(root).as_posix()] = (st.st_size, st.st_mtime_ns)
    return snap


def _make_tree_readonly(root: Path) -> None:
    for dirpath, _, filenames in os.walk(root):
        for fn in filenames:
            os.chmod(Path(dirpath) / fn, stat.S_IREAD)


def _make_tree_writable(root: Path) -> None:
    for dirpath, _, filenames in os.walk(root):
        for fn in filenames:
            try:
                os.chmod(Path(dirpath) / fn, stat.S_IWRITE | stat.S_IREAD)
            except OSError:
                pass


def build_bare_environment(app_data_dir: Path, extra: dict[str, str] | None = None) -> dict[str, str]:
    """Construct a clean environment with system Python stripped from `PATH` and isolated `%APPDATA%`."""
    env: dict[str, str] = {}
    for key in (
        "SYSTEMROOT",
        "SystemRoot",
        "SYSTEMDRIVE",
        "SystemDrive",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
        "HOME",
        "USERPROFILE",
    ):
        val = os.environ.get(key)
        if val is not None:
            env[key] = val

    if os.name == "nt":
        sys_root = os.environ.get("SystemRoot", r"C:\Windows")
        env["PATH"] = str(Path(sys_root) / "System32")
    else:
        env["PATH"] = "/usr/bin:/bin"

    temp_dir = app_data_dir / "_tmp"
    temp_dir.mkdir(parents=True, exist_ok=True)
    env["TEMP"] = str(temp_dir)
    env["TMP"] = str(temp_dir)
    env["APPDATA"] = str(app_data_dir)
    env["LOCALAPPDATA"] = str(app_data_dir)
    env["COMFYVIEW_APP_DATA_DIR"] = str(app_data_dir / "com.kill9.comfyview")
    env["COMFYVIEW_V3_DATA"] = str(app_data_dir / "com.kill9.comfyview" / "preference-lab" / "v3")
    env["COMFYVIEW_DISABLE_DEV_FALLBACK"] = "1"
    env["PYTHONNOUSERSITE"] = "1"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"

    if extra:
        env.update(extra)
    return env


def run_bare_smoke_test(
    install_root: Path,
    *,
    check_bootstrap_cli: bool = True,
    readonly: bool = True,
    device: str = "auto",
    timeout_secs: float = 120.0,
) -> dict[str, Any]:
    """Run bare-environment `ai-bootstrap status` + `ml_worker` `ping` + `produce` smoke test."""
    install_root = install_root.resolve()
    ai_root = install_root / "ai-composer"
    py_exe = ai_root / "runtime" / "python.exe"
    if not py_exe.is_file():
        py_exe = ai_root / "runtime" / "Scripts" / "python.exe"
    if not py_exe.is_file():
        raise FileNotFoundError(f"Portable python.exe not found under {ai_root / 'runtime'}")

    gpui_exe = install_root / "comfyview-gpui.exe"
    base_suite = ai_root / "base_suite"
    danbooru_csv = ai_root / "tags" / "danbooru.csv"

    with tempfile.TemporaryDirectory(prefix="comfy_bare_smoke_") as tmp:
        tmp_root = Path(tmp)
        iso_appdata = tmp_root / "appdata"
        external_cwd = tmp_root / "external_cwd"
        iso_appdata.mkdir(parents=True, exist_ok=True)
        external_cwd.mkdir(parents=True, exist_ok=True)

        if readonly:
            _make_tree_readonly(install_root)
        before_snap = _snapshot_tree(install_root) if readonly else None

        try:
            bootstrap_status: dict[str, Any] | None = None
            if check_bootstrap_cli:
                if not gpui_exe.is_file():
                    raise FileNotFoundError(f"comfyview-gpui.exe not found at {gpui_exe}")
                cli_env = build_bare_environment(iso_appdata)
                st_proc = subprocess.run(
                    [str(gpui_exe), "ai-bootstrap", "status", "--json"],
                    cwd=str(external_cwd),
                    env=cli_env,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=30,
                    check=False,
                )
                if st_proc.returncode != 0:
                    raise RuntimeError(
                        f"ai-bootstrap status failed (rc={st_proc.returncode}): {st_proc.stderr}"
                    )
                bootstrap_status = json.loads(st_proc.stdout)
                if not bootstrap_status.get("ready"):
                    raise RuntimeError(f"Expected ready=True in bare smoke test, got {bootstrap_status!r}")
                if bootstrap_status.get("runtime_provenance") != "portable_beside_exe":
                    raise RuntimeError(
                        f"Expected runtime_provenance='portable_beside_exe', got {bootstrap_status!r}"
                    )

            worker_extra: dict[str, str] = {
                "COMFYVIEW_BASE_SUITE_DIR": str(base_suite),
                "COMFYVIEW_BUNDLED_DANBOORU_CSV": str(danbooru_csv),
                "COMFYVIEW_TOOLS_DIR": str(ai_root / "tools"),
            }
            if gpui_exe.is_file():
                worker_extra["COMFYVIEW_LEXICON_BIN"] = str(gpui_exe)
            worker_env = build_bare_environment(iso_appdata, worker_extra)

            proc = subprocess.Popen(
                [
                    str(py_exe),
                    "-B",
                    "-X",
                    "utf8",
                    "-u",
                    "-W",
                    "ignore",
                    "-m",
                    "v3.ml_worker",
                    "--idle-unload-secs",
                    "0",
                ],
                cwd=str(external_cwd),
                env=worker_env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
            try:
                def _rpc(req_id: int, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
                    payload = {"jsonrpc": "2.0", "id": req_id, "method": method}
                    if params is not None:
                        payload["params"] = params
                    proc.stdin.write((json.dumps(payload) + "\n").encode("utf-8"))
                    proc.stdin.flush()
                    deadline = time.monotonic() + timeout_secs
                    while time.monotonic() < deadline:
                        raw = proc.stdout.readline()
                        if not raw:
                            stderr_txt = proc.stderr.read().decode("utf-8", errors="replace")
                            raise RuntimeError(
                                f"ml_worker exited prematurely during {method!r}:\n{stderr_txt}"
                            )
                        msg = json.loads(raw.decode("utf-8", errors="replace"))
                        if msg.get("id") == req_id:
                            if "error" in msg and msg["error"] is not None:
                                raise RuntimeError(f"ml_worker RPC error for {method!r}: {msg['error']}")
                            return msg["result"]
                    raise TimeoutError(f"ml_worker timed out waiting for {method!r}")

                ping_res = _rpc(1, "ping")
                if not ping_res.get("ok"):
                    raise RuntimeError(f"Unhealthy ml_worker ping: {ping_res!r}")

                produce_res = _rpc(
                    2,
                    "produce",
                    {
                        "count": 2,
                        "pair_share": 0.5,
                        "explore": 0.0,
                        "anti_near": False,
                        "device": device,
                        "seed": 42,
                        "no_ledger": True,
                    },
                )
                prompts = produce_res.get("prompts") or []
                if len(prompts) != 2 or not all(isinstance(p, str) and p.strip() for p in prompts):
                    raise RuntimeError(f"Unexpected smoke produce response: {produce_res!r}")
            finally:
                try:
                    proc.stdin.close()
                except OSError:
                    pass
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
                for pipe in (proc.stdout, proc.stderr):
                    try:
                        pipe.close()
                    except OSError:
                        pass

            if readonly and before_snap is not None:
                after_snap = _snapshot_tree(install_root)
                if after_snap != before_snap:
                    raise RuntimeError("Read-only install tree was mutated during bare smoke test!")
                pyc_files = list(install_root.rglob("*.pyc")) + list(install_root.rglob("__pycache__"))
                if pyc_files:
                    raise RuntimeError(f"Bytecode artifacts created inside read-only install root: {pyc_files}")

            return {
                "ok": True,
                "bootstrap_status": bootstrap_status,
                "ping_pid": int(ping_res["pid"]),
                "device": produce_res.get("device"),
                "prompt_count": len(prompts),
                "readonly_verified": readonly,
            }
        finally:
            if readonly:
                _make_tree_writable(install_root)


def _resolve_pack_archives_from_manifest(
    manifest_path: Path,
    packs_dir: Path,
    pack_key: str,
) -> list[Path]:
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    shards = data[pack_key]["shards"]
    return [packs_dir / s["file_name"] for s in shards]


def build_arg_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(
        description="Build reproducible AI Composer packs, manifest, and Full-Offline staging."
    )
    sub = ap.add_subparsers(dest="cmd", required=True)

    bp = sub.add_parser("build-base-pack", help="Verify/build base_suite and emit ai-composer-base-pack")
    bp.add_argument("--repo-root", type=Path, default=REPO_ROOT)
    bp.add_argument("--base-suite", type=Path, required=True)
    bp.add_argument("--danbooru-csv", type=Path, required=True)
    bp.add_argument("--out-dir", type=Path, required=True)
    bp.add_argument("--version", required=True)
    bp.add_argument("--build-base", action="store_true")
    bp.add_argument("--pool", type=Path, default=None)
    bp.add_argument("--device", default="auto", choices=("auto", "cpu", "cuda"))
    bp.add_argument("--epochs", type=int, default=12)
    bp.add_argument("--max-asset-bytes", type=int, default=MAX_ASSET_BYTES)
    bp.add_argument("--desc-out", type=Path, default=None)

    rp = sub.add_parser("build-runtime-pack", help="Provision isolated portable Python 3.12 runtime pack")
    rp.add_argument("--tier", required=True, choices=("cpu", "cuda"))
    rp.add_argument("--out-dir", type=Path, required=True)
    rp.add_argument("--version", required=True)
    rp.add_argument("--from-runtime-dir", type=Path, default=None)
    rp.add_argument("--python-version", default=DEFAULT_EMBED_PYTHON_VERSION)
    rp.add_argument("--vcpp-dir", type=Path, action="append", default=[])
    rp.add_argument("--max-asset-bytes", type=int, default=MAX_ASSET_BYTES)
    rp.add_argument("--smoke-base-pack-dir", type=Path, default=None)
    rp.add_argument("--smoke-exe", type=Path, default=None)
    rp.add_argument("--skip-smoke", action="store_true")
    rp.add_argument("--desc-out", type=Path, default=None)

    wm = sub.add_parser("write-manifest", help="Emit ai-composer-manifest.json matching ReleasePackManifest")
    wm.add_argument("--out", type=Path, required=True)
    wm.add_argument("--version", required=True)
    wm.add_argument("--base-desc", type=Path, required=True)
    wm.add_argument("--cpu-desc", type=Path, required=True)
    wm.add_argument("--cuda-desc", type=Path, required=True)

    so = sub.add_parser("stage-full-offline", help="Stage Track 2 Full-Offline pre-bundled layout")
    so.add_argument("--out-dir", type=Path, required=True)
    so.add_argument("--exe", type=Path, required=True)
    so.add_argument("--readme", type=Path, default=REPO_ROOT / "README.md")
    so.add_argument("--version", required=True)
    so.add_argument("--tier", default="cuda", choices=("cpu", "cuda"))
    so.add_argument("--manifest", type=Path, default=None)
    so.add_argument("--packs-dir", type=Path, default=None)
    so.add_argument("--base-pack", type=Path, action="append", default=[])
    so.add_argument("--runtime-pack", type=Path, action="append", default=[])
    so.add_argument("--smoke-test", action="store_true")

    sm = sub.add_parser("smoke-test", help="Run bare-environment smoke test on staged Full-Offline dir")
    sm.add_argument("--install-root", type=Path, required=True)
    sm.add_argument("--device", default="auto", choices=("auto", "cpu", "cuda"))
    sm.add_argument("--no-readonly", action="store_true")
    sm.add_argument("--skip-cli", action="store_true")

    return ap


def main(argv: list[str] | None = None) -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    args = build_arg_parser().parse_args(argv)

    if args.cmd == "build-base-pack":
        desc = build_base_pack(
            repo_root=args.repo_root,
            base_suite_dir=args.base_suite,
            danbooru_csv=args.danbooru_csv,
            out_dir=args.out_dir,
            version=args.version,
            build_base=args.build_base,
            pool_path=args.pool,
            device=args.device,
            epochs=args.epochs,
            max_asset_bytes=args.max_asset_bytes,
        )
        if args.desc_out is not None:
            _write_json_atomic(args.desc_out, desc)
        print(json.dumps(desc, indent=2, ensure_ascii=False))
        return 0

    if args.cmd == "build-runtime-pack":
        desc = build_runtime_pack(
            tier=args.tier,
            out_dir=args.out_dir,
            version=args.version,
            from_runtime_dir=args.from_runtime_dir,
            python_version=args.python_version,
            vcpp_search_dirs=args.vcpp_dir,
            max_asset_bytes=args.max_asset_bytes,
            smoke_base_pack_dir=args.smoke_base_pack_dir,
            smoke_exe_path=args.smoke_exe,
            skip_smoke=args.skip_smoke,
        )
        if args.desc_out is not None:
            _write_json_atomic(args.desc_out, desc)
        print(json.dumps(desc, indent=2, ensure_ascii=False))
        return 0

    if args.cmd == "write-manifest":
        base_desc = json.loads(args.base_desc.read_text(encoding="utf-8"))
        cpu_desc = json.loads(args.cpu_desc.read_text(encoding="utf-8"))
        cuda_desc = json.loads(args.cuda_desc.read_text(encoding="utf-8"))
        manifest = write_manifest(
            out_path=args.out,
            version=args.version,
            base_pack=base_desc,
            runtime_cpu=cpu_desc,
            runtime_cuda=cuda_desc,
        )
        print(json.dumps(manifest, indent=2, ensure_ascii=False))
        return 0

    if args.cmd == "stage-full-offline":
        base_archives = list(args.base_pack)
        rt_archives = list(args.runtime_pack)
        if args.manifest is not None:
            packs_dir = args.packs_dir or args.manifest.parent
            if not base_archives:
                base_archives = _resolve_pack_archives_from_manifest(
                    args.manifest, packs_dir, "base_pack"
                )
            if not rt_archives:
                rt_key = "runtime_cuda" if args.tier == "cuda" else "runtime_cpu"
                rt_archives = _resolve_pack_archives_from_manifest(
                    args.manifest, packs_dir, rt_key
                )
        res = stage_full_offline(
            out_dir=args.out_dir,
            exe_path=args.exe,
            readme_path=args.readme,
            base_pack_archives=base_archives,
            runtime_pack_archives=rt_archives,
            runtime_tier=args.tier,
            version=args.version,
            run_smoke=args.smoke_test,
        )
        print(json.dumps(res, indent=2, ensure_ascii=False))
        return 0

    if args.cmd == "smoke-test":
        res = run_bare_smoke_test(
            args.install_root,
            check_bootstrap_cli=not args.skip_cli,
            readonly=not args.no_readonly,
            device=args.device,
        )
        print(json.dumps(res, indent=2, ensure_ascii=False))
        return 0

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
