"""Resident JSON-RPC 2.0 PyTorch ML Worker for ComfyView (`tools/v3/ml_worker.py`).

Consolidates GPU/PyTorch inference & training (`lora_produce`, `lora_retrain`, `lora_lm`,
`failure_ml`, `qwen_reranker`, `pixai_eval`, `gen`) into one long-lived stdio JSON-RPC 2.0 daemon
with OS FD 1 protocol isolation, model cache invalidation on `train`/`rollback`, and thread-safe
idle VRAM auto-unload.

Usage:
    python -X utf8 -u -W ignore -m v3.ml_worker [--idle-unload-secs 120]
"""
import argparse
import collections
from concurrent.futures import ThreadPoolExecutor
import gc
import json
import math
import os
import random
import sys
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
EXP = os.path.normpath(os.path.join(TOOLS, "..", "experiments"))
for _p in (TOOLS, os.path.join(EXP, "multicast"), os.path.join(EXP, "autoloop"), os.path.join(EXP, "py")):
    if os.path.isdir(_p) and _p not in sys.path:
        sys.path.append(_p)

JSONRPC_PARSE_ERROR = -32700
JSONRPC_INVALID_REQUEST = -32600
JSONRPC_METHOD_NOT_FOUND = -32601
JSONRPC_INVALID_PARAMS = -32602
JSONRPC_INTERNAL_ERROR = -32603
CUDA_FALLBACK_DEVICE_LABEL = "cpu (CUDA driver fallback)"


class InvalidParamsError(ValueError):
    """Raised when JSON-RPC method parameters fail validation."""


class ProtoIO:
    """Thread-safe newline-delimited JSON-RPC writer isolated onto duplicated OS FD 1."""

    def __init__(self, out_stream, own_stream=False):
        self._out = out_stream
        self._own = own_stream
        self._write_lock = threading.Lock()
        self._closed = False

    @classmethod
    def from_isolated_stdio(cls):
        if hasattr(sys.stdin, "reconfigure"):
            sys.stdin.reconfigure(encoding="utf-8", errors="replace")
        if hasattr(sys.stderr, "reconfigure"):
            sys.stderr.reconfigure(encoding="utf-8", errors="replace")
        sys.stdout.flush()
        proto_fd = os.dup(1)
        os.set_inheritable(proto_fd, False)
        os.dup2(2, 1)
        sys.stdout = sys.stderr
        proto_out = os.fdopen(proto_fd, "w", encoding="utf-8", buffering=1)
        return cls(proto_out, own_stream=True)

    def send(self, payload):
        line = json.dumps(payload, ensure_ascii=False) + "\n"
        with self._write_lock:
            if not self._closed:
                self._out.write(line)
                self._out.flush()

    def send_result(self, req_id, result):
        self.send({"jsonrpc": "2.0", "id": req_id, "result": result})

    def send_error(self, req_id, code, message, data=None):
        err = {"code": int(code), "message": str(message)}
        if data is not None:
            err["data"] = data
        self.send({"jsonrpc": "2.0", "id": req_id, "error": err})

    def send_progress(self, req_id, pct, stage):
        self.send({
            "jsonrpc": "2.0",
            "method": "progress",
            "params": {"request_id": req_id, "pct": float(pct), "stage": str(stage)},
        })

    def close(self):
        with self._write_lock:
            if not self._closed:
                self._closed = True
                try:
                    self._out.flush()
                finally:
                    if self._own:
                        self._out.close()


def _mtime_of(path):
    if not path:
        return None
    try:
        return os.path.getmtime(path)
    except OSError:
        return None


def _cuda_stats(fallback_reason=None):
    empty = {
        "available": False,
        "device_name": None,
        "allocated_bytes": 0,
        "allocated_mb": 0.0,
        "reserved_bytes": 0,
        "reserved_mb": 0.0,
        "max_allocated_bytes": 0,
    }
    if fallback_reason is not None:
        empty["fallback_reason"] = fallback_reason
    torch = sys.modules.get("torch")
    if torch is None:
        try:
            import torch  # noqa: WPS433
        except Exception:
            return empty
    try:
        if not torch.cuda.is_available():
            return empty
        alloc = int(torch.cuda.memory_allocated())
        resv = int(torch.cuda.memory_reserved())
        max_alloc = int(torch.cuda.max_memory_allocated())
    except Exception:
        return empty
    try:
        dev_name = torch.cuda.get_device_name(0)
    except Exception:
        dev_name = None
    out = {
        "available": True,
        "device_name": dev_name,
        "allocated_bytes": alloc,
        "allocated_mb": round(alloc / (1024.0 * 1024.0), 3),
        "reserved_bytes": resv,
        "reserved_mb": round(resv / (1024.0 * 1024.0), 3),
        "max_allocated_bytes": max_alloc,
    }
    if fallback_reason is not None:
        out["fallback_reason"] = fallback_reason
    return out


def _split_csv_tags(val, lower_underscore=True):
    if val is None:
        return []
    if isinstance(val, (list, tuple)):
        items = [str(x).strip() for x in val if str(x).strip()]
    elif isinstance(val, str):
        items = [t.strip() for t in val.split(",") if t.strip()]
    else:
        raise InvalidParamsError(f"expected string or list of tags, got {type(val).__name__}")
    if lower_underscore:
        return [t.lower().replace("_", " ") for t in items]
    return items


def _coerce_int(val, name, default=None, min_val=None):
    if val is None:
        if default is not None:
            out = default
        else:
            raise InvalidParamsError(f"invalid {name}: {val!r}")
    elif isinstance(val, (bool, float)):
        raise InvalidParamsError(f"invalid {name}: {val!r}")
    else:
        try:
            out = int(val)
        except (TypeError, ValueError) as exc:
            raise InvalidParamsError(f"invalid {name}: {val!r}") from exc
    if min_val is not None and out < min_val:
        raise InvalidParamsError(f"invalid {name}: must be >= {min_val}, got {out}")
    return out


def _coerce_float(val, name, default=None, lo=None, hi=None, clamp=False):
    if val is None:
        if default is not None:
            out = float(default)
        else:
            raise InvalidParamsError(f"invalid {name}: {val!r}")
    elif isinstance(val, bool):
        raise InvalidParamsError(f"invalid {name}: {val!r}")
    else:
        try:
            out = float(val)
        except (TypeError, ValueError) as exc:
            raise InvalidParamsError(f"invalid {name}: {val!r}") from exc
    if not math.isfinite(out):
        raise InvalidParamsError(f"invalid {name}: must be finite, got {val!r}")
    if clamp:
        if lo is not None:
            out = max(lo, out)
        if hi is not None:
            out = min(hi, out)
    else:
        if lo is not None and out < lo:
            raise InvalidParamsError(f"invalid {name}: must be >= {lo}, got {out}")
        if hi is not None and out > hi:
            raise InvalidParamsError(f"invalid {name}: must be <= {hi}, got {out}")
    return out


def _parse_boost(val, boost_val=2.0):
    if not val:
        return {}
    if isinstance(val, dict):
        return {
            str(k).strip().lower().replace("_", " "): _coerce_float(v, f"boost[{k!r}]")
            for k, v in val.items()
            if str(k).strip()
        }
    if isinstance(val, (str, list, tuple)):
        return {t: float(boost_val) for t in _split_csv_tags(val, lower_underscore=True)}
    raise InvalidParamsError(f"invalid boost parameter type: {type(val).__name__}")


def _parse_prompts_tags(prompts):
    if not isinstance(prompts, list):
        raise InvalidParamsError("`prompts` must be a list of tag lists or comma-separated strings")
    out = []
    for p in prompts:
        if isinstance(p, str):
            out.append([t.strip().replace("_", " ") for t in p.split(",") if t.strip()])
        elif isinstance(p, (list, tuple)):
            out.append([str(t).strip().replace("_", " ") for t in p if str(t).strip()])
        else:
            raise InvalidParamsError(f"invalid prompt entry type: {type(p).__name__}")
    return out


class ModelManager:
    """Thread-safe model cache and GPU execution coordinator with idle VRAM auto-unload."""

    def __init__(self, idle_unload_secs=120.0):
        self._lock = threading.RLock()
        self._meta_lock = threading.Lock()
        self._idle_unload_secs = max(0.0, float(idle_unload_secs))
        self._busy_count = 0
        self._last_activity = time.monotonic()

        self._lora_producer = None
        self._lora_key = None
        self._lora_label = None

        self._base_producer = None
        self._base_key = None
        self._base_label = None

        self._gen = None
        self._gen_key = None
        self._gen_label = None

        self._critic = None
        self._critic_key = None
        self._critic_label = None

        self._qwen = None
        self._qwen_key = None
        self._qwen_label = None

        self._loaded_labels = []
        self._cuda_fallback_reason = None
        self._stop_event = threading.Event()
        self._watchdog = None

    def start_watchdog(self):
        if self._idle_unload_secs <= 0.0:
            return
        if self._watchdog is not None and self._watchdog.is_alive():
            return
        interval = min(5.0, max(0.25, self._idle_unload_secs / 4.0))

        def _loop():
            while not self._stop_event.wait(interval):
                if not self._lock.acquire(blocking=False):
                    continue
                try:
                    with self._meta_lock:
                        has_loaded = bool(self._loaded_labels)
                        busy = self._busy_count > 0
                        elapsed = time.monotonic() - self._last_activity
                    if not busy and has_loaded and elapsed >= self._idle_unload_secs:
                        self.unload_vram()
                except Exception as exc:
                    print(f"! ml_worker watchdog error: {exc}", file=sys.stderr, flush=True)
                finally:
                    self._lock.release()

        self._watchdog = threading.Thread(target=_loop, name="ml-worker-vram-watchdog", daemon=True)
        self._watchdog.start()

    def stop_watchdog(self):
        self._stop_event.set()
        if self._watchdog is not None and self._watchdog.is_alive():
            self._watchdog.join(timeout=2.0)

    def _refresh_labels_locked(self):
        labels = []
        if self._lora_producer is not None and self._lora_label:
            labels.append(self._lora_label)
        if self._base_producer is not None and self._base_label:
            labels.append(self._base_label)
        if self._gen is not None and self._gen_label:
            labels.append(self._gen_label)
        if self._critic is not None and self._critic_label:
            labels.append(self._critic_label)
        if self._qwen is not None and self._qwen_label:
            labels.append(self._qwen_label)
        with self._meta_lock:
            self._loaded_labels = labels

    def status(self):
        with self._meta_lock:
            busy = self._busy_count > 0
            loaded = list(self._loaded_labels)
            fallback_reason = self._cuda_fallback_reason
        return {
            "ok": True,
            "busy": busy,
            "idle_unload_secs": self._idle_unload_secs,
            "loaded": loaded,
            "cuda": _cuda_stats(fallback_reason=fallback_reason),
        }

    def _get_cuda_fallback_reason(self):
        with self._meta_lock:
            return self._cuda_fallback_reason

    def _set_cuda_fallback_reason(self, reason):
        with self._meta_lock:
            self._cuda_fallback_reason = str(reason) if reason else "CUDA error"

    def _handle_cuda_fallback(self, exc, context):
        reason = str(exc) or type(exc).__name__
        print(
            f"! CUDA failed during {context} ({reason}); clearing CUDA state and retrying on cpu",
            file=sys.stderr,
            flush=True,
        )
        self.unload_vram()
        self._set_cuda_fallback_reason(reason)
        return reason

    def _begin_busy(self):
        with self._meta_lock:
            self._busy_count += 1
            self._last_activity = time.monotonic()

    def _end_busy(self):
        with self._meta_lock:
            self._busy_count = max(0, self._busy_count - 1)
            self._last_activity = time.monotonic()

    def unload_vram(self):
        with self._lock:
            before = _cuda_stats()
            lp, self._lora_producer, self._lora_key, self._lora_label = (
                self._lora_producer, None, None, None
            )
            bp, self._base_producer, self._base_key, self._base_label = (
                self._base_producer, None, None, None
            )
            gn, self._gen, self._gen_key, self._gen_label = (
                self._gen, None, None, None
            )
            qw, self._qwen, self._qwen_key, self._qwen_label = (
                self._qwen, None, None, None
            )
            self._critic = None
            self._critic_key = None
            self._critic_label = None
            self._refresh_labels_locked()

            if lp is not None:
                try:
                    lp.close()
                except Exception as exc:
                    print(f"! error closing lora_producer: {exc}", file=sys.stderr, flush=True)
            if bp is not None:
                try:
                    if hasattr(bp, "close"):
                        bp.close()
                except Exception as exc:
                    print(f"! error closing base_producer: {exc}", file=sys.stderr, flush=True)
            if gn is not None:
                try:
                    if hasattr(gn, "close"):
                        gn.close()
                except Exception as exc:
                    print(f"! error closing gen: {exc}", file=sys.stderr, flush=True)
            if qw is not None:
                try:
                    qw.close()
                except Exception as exc:
                    print(f"! error closing qwen_reranker: {exc}", file=sys.stderr, flush=True)

            gc.collect()
            torch = sys.modules.get("torch")
            if torch is not None:
                try:
                    if torch.cuda.is_available():
                        torch.cuda.empty_cache()
                        torch.cuda.ipc_collect()
                except Exception as exc:
                    print(f"! error clearing CUDA cache during unload_vram: {exc}", file=sys.stderr, flush=True)
            after = _cuda_stats(fallback_reason=self._get_cuda_fallback_reason())
            return {"unloaded": True, "before_cuda": before, "after_cuda": after}

    def _drop_lora_producer_locked(self):
        if self._lora_producer is not None:
            prod, self._lora_producer, self._lora_key, self._lora_label = (
                self._lora_producer, None, None, None
            )
            self._refresh_labels_locked()
            try:
                prod.close()
            except Exception as exc:
                print(f"! error closing stale lora_producer: {exc}", file=sys.stderr, flush=True)

    def _resolve_lora_mode(self, device, use_qwen_reranker, reranker_path):
        import torch
        from v3.qwen_reranker import QWEN_TOKENIZER, QWEN_WEIGHTS, RERANKER_PATH, comfy_is_busy
        from v3.store import resolve_kb_read_path

        cuda_ok = torch.cuda.is_available()
        busy = comfy_is_busy() if cuda_ok else False
        if device == "auto":
            resolved_dev = "cuda" if (cuda_ok and not busy) else "cpu"
            if resolved_dev == "cpu" and use_qwen_reranker == "auto":
                use_qwen_reranker = "off"
        elif device == "cpu":
            resolved_dev = "cpu"
            if use_qwen_reranker == "auto":
                use_qwen_reranker = "off"
        elif device == "cuda":
            if not cuda_ok:
                raise RuntimeError("CUDA requested, but PyTorch CUDA is unavailable")
            resolved_dev = "cuda"
        else:
            raise InvalidParamsError(f"invalid device: {device}")

        rp = reranker_path or resolve_kb_read_path("qwen_reranker.pt", fallback_path=RERANKER_PATH)
        qwen_ready = (
            cuda_ok
            and os.path.exists(QWEN_WEIGHTS)
            and os.path.isdir(QWEN_TOKENIZER)
            and bool(rp)
            and os.path.exists(rp)
        )
        if use_qwen_reranker == "on":
            qwen_active = qwen_ready
        elif use_qwen_reranker == "auto":
            qwen_active = qwen_ready and not busy
        elif use_qwen_reranker == "off":
            qwen_active = False
        else:
            raise InvalidParamsError(f"invalid use_qwen_reranker: {use_qwen_reranker}")
        return resolved_dev, qwen_active, rp

    def run_lora_produce(self, params, progress_cb=None):
        gen_mode = params.get("gen")
        algo = params.get("algo")
        if gen_mode not in (None, "lora_keep", "base"):
            raise InvalidParamsError(f"invalid gen mode: {gen_mode}")
        if algo not in (None, "lora_keep", "base", "r8"):
            raise InvalidParamsError(f"invalid algo: {algo}")

        use_legacy_base = (gen_mode == "base") or (gen_mode is None and algo in ("base", "r8"))

        raw_n = params.get("n") if params.get("n") is not None else params.get("count")
        n = _coerce_int(raw_n, "n/count", default=100, min_val=1)

        raw_pair = params.get("pair") if params.get("pair") is not None else params.get("pair_share")
        pair_share = _coerce_float(raw_pair, "pair_share", default=0.5, lo=0.0, hi=1.0, clamp=True)

        explore = _coerce_float(params.get("explore"), "explore", default=0.15, lo=0.0, hi=0.5, clamp=True)
        if "no_near_penalty" in params:
            anti_near = not bool(params["no_near_penalty"])
        else:
            anti_near = bool(params.get("anti_near", True))

        must = _split_csv_tags(params.get("must"), lower_underscore=True)
        ban = _split_csv_tags(params.get("ban"), lower_underscore=True)
        character = _split_csv_tags(params.get("character"), lower_underscore=False)
        boost = _parse_boost(params.get("boost"))
        no_ledger = bool(params.get("no_ledger", False))
        seed_val = params.get("seed")
        seed = _coerce_int(seed_val, "seed") if seed_val is not None else None
        rng = random.Random(seed) if seed is not None else random.Random()
        raw_cs = params.get("chunk_size")
        chunk_size = _coerce_int(raw_cs, "chunk_size", min_val=1) if raw_cs is not None else None

        self._begin_busy()
        try:
            with self._lock:
                if use_legacy_base:
                    from v3.produce import STATE as BASE_STATE, Producer
                    base_algo = algo or "base"
                    raw_temp = params.get("temp")
                    temp = _coerce_float(raw_temp, "temp", lo=1e-4) if raw_temp is not None else None
                    cards = bool(params.get("cards", False))
                    device_req = params.get("device") or "cpu"
                    if device_req not in ("auto", "cpu", "cuda"):
                        raise InvalidParamsError(f"invalid device: {device_req}")
                    model_dir = params.get("model_dir")
                    eff_state = None if no_ledger else (params.get("state_path") or BASE_STATE)
                    eff_must = list(dict.fromkeys(character + must)) if character else must

                    def _exec_legacy(target_dev, device_label):
                        key = (
                            target_dev,
                            base_algo,
                            bool(cards),
                            temp,
                            model_dir,
                            eff_state,
                            _mtime_of(os.path.join(model_dir, "best.pt")) if model_dir else None,
                        )
                        if self._base_producer is None or self._base_key != key:
                            if self._base_producer is not None:
                                old_bp, self._base_producer, self._base_key, self._base_label = (
                                    self._base_producer, None, None, None
                                )
                                self._refresh_labels_locked()
                                if hasattr(old_bp, "close"):
                                    old_bp.close()
                            self._base_producer = Producer(
                                random.Random(rng.getrandbits(64)),
                                state=eff_state,
                                cards=cards,
                                model_dir=model_dir,
                                temp=temp,
                                algo=base_algo,
                                device=target_dev,
                            )
                            self._base_key = key
                            self._base_label = f"Producer({target_dev}:{base_algo})"
                            self._refresh_labels_locked()

                        prod = self._base_producer
                        prod.rng = random.Random(rng.getrandbits(64))
                        if progress_cb is not None:
                            progress_cb(0.0, f"DEVICE {device_label}")
                        lines = []
                        shorts = []
                        for k in range(n):
                            cast = "pair" if rng.random() < pair_share else "solo"
                            T = prod.one(cast, eff_must, ban, boost)
                            lines.append(", ".join(T))
                            shorts.append(list(prod.short))
                            if not no_ledger and (k + 1) % 25 == 0:
                                prod.save()
                            if progress_cb is not None:
                                progress_cb(round((k + 1) * 100.0 / n, 1), f"{k + 1}/{n}")
                        if not no_ledger:
                            prod.save()
                        return {
                            "prompts": lines,
                            "device": str(device_label),
                            "short": shorts,
                            "count": len(lines),
                            "meta": [],
                        }

                    if device_req == "auto":
                        prior_fb = self._get_cuda_fallback_reason()
                        if prior_fb is not None:
                            return _exec_legacy("cpu", CUDA_FALLBACK_DEVICE_LABEL)
                        try:
                            import torch
                            cand_dev = "cuda" if torch.cuda.is_available() else "cpu"
                            return _exec_legacy(cand_dev, cand_dev)
                        except (RuntimeError, AssertionError) as exc:
                            self._handle_cuda_fallback(exc, "run_lora_produce(base)")
                            return _exec_legacy("cpu", CUDA_FALLBACK_DEVICE_LABEL)
                    return _exec_legacy(device_req, device_req)

                from v3.failure_ml import MODEL_PATH as DEFAULT_CRITIC
                from v3.lora_produce import MultiLoRAArmProducer, is_base_suite, load_policy
                from v3.store import (
                    _active_data_dir,
                    connection,
                    record_generated_prompts,
                    resolve_active_suite_dir,
                    resolve_kb_read_path,
                )

                explicit_suite = params.get("suite_dir")
                if explicit_suite:
                    suite_dir = explicit_suite
                else:
                    suite_dir, _ = resolve_active_suite_dir()
                base_mode = is_base_suite(suite_dir)
                if base_mode:
                    critic_path = None
                    reranker_path_arg = None
                    qwen_req = "off"
                else:
                    critic_path = params.get("critic_path") or resolve_kb_read_path("failure_ml.pt", fallback_path=DEFAULT_CRITIC)
                    reranker_path_arg = params.get("reranker_path")
                    if params.get("no_qwen_reranker", False):
                        qwen_req = "off"
                    else:
                        qwen_req = params.get("use_qwen_reranker") or "auto"
                device_req = params.get("device") or "auto"
                if device_req not in ("auto", "cpu", "cuda"):
                    raise InvalidParamsError(f"invalid device: {device_req}")
                if qwen_req not in ("auto", "on", "off"):
                    raise InvalidParamsError(f"invalid use_qwen_reranker: {qwen_req}")

                eff_state = (
                    None
                    if no_ledger
                    else (params.get("state_path") or os.path.join(_active_data_dir(), "lora_produce_state.json"))
                )
                eff_db_path = os.environ.get("COMFYVIEW_V3_DB") or os.path.join(_active_data_dir(), "v3.sqlite")

                def _exec_lora(resolved_dev, qwen_active, rp, device_label_override=None):
                    model_mtimes = (
                        _mtime_of(os.path.join(suite_dir, "best.pt")),
                        _mtime_of(os.path.join(suite_dir, "corpus.json")),
                        _mtime_of(os.path.join(suite_dir, "policy.json")),
                        _mtime_of(os.path.join(suite_dir, "active_meta.json")),
                        _mtime_of(critic_path),
                        _mtime_of(rp) if qwen_active else None,
                    )
                    key = (resolved_dev, qwen_active, suite_dir, critic_path, rp if qwen_active else None, model_mtimes, eff_state)
                    if self._lora_producer is None or self._lora_key != key:
                        self._drop_lora_producer_locked()
                        pol = load_policy(suite_dir)
                        ex = pol["exploit"]
                        self._lora_producer = MultiLoRAArmProducer(
                            random.Random(rng.getrandbits(64)),
                            w_ts=ex["w_ts"],
                            w_keep=ex["w_keep"],
                            w_fail=ex["w_fail"],
                            w_ml_step=0.0 if base_mode else ex["w_ml_step"],
                            use_ml_selector=True,
                            novel_bonus=ex["novel_bonus"],
                            device=resolved_dev,
                            suite_dir=suite_dir,
                            critic_path=critic_path,
                            state_path=eff_state,
                            policy=pol,
                            reranker_path=rp,
                            use_qwen_reranker="on" if qwen_active else "off",
                        )
                        self._lora_key = key
                        mode_lbl = f"{self._lora_producer.dev}+qwen3" if self._lora_producer.qwen_reranker is not None else str(self._lora_producer.dev)
                        self._lora_label = f"MultiLoRAArmProducer({mode_lbl})"
                        self._refresh_labels_locked()

                    prod = self._lora_producer
                    prod.rng = random.Random(rng.getrandbits(64))
                    if device_label_override is not None:
                        mode = device_label_override
                    else:
                        mode = f"{prod.dev}+qwen3" if getattr(prod, "qwen_reranker", None) is not None else str(getattr(prod, "dev", "cpu"))
                    if progress_cb is not None:
                        progress_cb(0.0, f"DEVICE {mode}")

                    casts = ["pair" if rng.random() < pair_share else "solo" for _ in range(n)]
                    lines = []
                    shorts = []
                    metas = []
                    ledger_entries = []
                    now = time.time()
                    batch_iter = prod.produce_batch(
                        casts,
                        must=must,
                        ban=ban,
                        boost=boost,
                        character=character,
                        explore=explore,
                        anti_near=anti_near,
                        chunk_size=chunk_size,
                    )
                    for k, (T, meta, short) in enumerate(batch_iter):
                        text = ", ".join(T)
                        lines.append(text)
                        shorts.append(list(short))
                        metas.append(meta)
                        if not no_ledger:
                            entry = dict(meta)
                            entry["text"] = text
                            entry["cast"] = casts[k]
                            entry["made"] = now + k * 1e-4
                            ledger_entries.append(entry)
                            if (k + 1) % 25 == 0:
                                prod.save()
                        if progress_cb is not None:
                            progress_cb(round((k + 1) * 100.0 / n, 1), f"{k + 1}/{n}")
                    if not no_ledger:
                        prod.save()
                        if ledger_entries:
                            with connection(eff_db_path) as con:
                                record_generated_prompts(con, ledger_entries)
                    return {
                        "prompts": lines,
                        "device": mode,
                        "short": shorts,
                        "count": len(lines),
                        "meta": metas,
                    }

                if device_req == "auto":
                    if self._get_cuda_fallback_reason() is not None:
                        _, _, rp = self._resolve_lora_mode("cpu", "off", reranker_path_arg)
                        return _exec_lora("cpu", False, rp, device_label_override=CUDA_FALLBACK_DEVICE_LABEL)
                    resolved_dev = "cpu"
                    try:
                        resolved_dev, qwen_active, rp = self._resolve_lora_mode(device_req, qwen_req, reranker_path_arg)
                        return _exec_lora(resolved_dev, qwen_active, rp)
                    except (RuntimeError, AssertionError) as exc:
                        if resolved_dev != "cuda" and "cuda" not in (str(exc) or "").lower():
                            raise
                        self._handle_cuda_fallback(exc, "run_lora_produce")
                        _, _, rp_cpu = self._resolve_lora_mode("cpu", "off", reranker_path_arg)
                        return _exec_lora("cpu", False, rp_cpu, device_label_override=CUDA_FALLBACK_DEVICE_LABEL)

                resolved_dev, qwen_active, rp = self._resolve_lora_mode(device_req, qwen_req, reranker_path_arg)
                return _exec_lora(resolved_dev, qwen_active, rp)
        finally:
            self._end_busy()

    def run_lora_retrain(self, params, progress_cb=None):
        from v3 import lora_retrain

        action = params.get("action")
        if action not in ("folders", "mark", "scan", "train", "rollback", "reset_to_base"):
            raise InvalidParamsError(f"invalid lora_retrain action: {action}")

        self._begin_busy()
        try:
            with self._lock:
                if action == "folders":
                    return lora_retrain.folders_data(scan_roots=params.get("scan_roots"))
                if action == "mark":
                    folder = params.get("folder")
                    if not folder or "done" not in params:
                        raise InvalidParamsError("`mark` requires `folder` and `done`")
                    return lora_retrain.mark_folder(
                        folder,
                        bool(params["done"]),
                        scan_roots=params.get("scan_roots"),
                    )
                if action == "scan":
                    return lora_retrain.scan_data(
                        no_near_copies=bool(params.get("no_near_copies", False)),
                        scan_roots=params.get("scan_roots"),
                        comfy_db=params.get("comfy_db"),
                        extra_prompts=params.get("extra_prompts"),
                    )
                if action == "rollback":
                    snapshot = params.get("snapshot")
                    if not snapshot:
                        raise InvalidParamsError("`rollback` requires `snapshot`")
                    self.unload_vram()
                    from v3.store import connection
                    default_critic, default_reranker = lora_retrain._default_kb_paths()
                    suite_dir = params.get("suite_dir") or lora_retrain._active_user_suite_dir()
                    critic_path = params.get("critic_path") or default_critic
                    reranker_path = params.get("reranker_path") or default_reranker
                    with connection(lora_retrain._active_v3_db_path()) as con:
                        try:
                            res = lora_retrain.rollback_snapshot(
                                snapshot,
                                suite_dir=suite_dir,
                                critic_path=critic_path,
                                reranker_path=reranker_path,
                                con=con,
                            )
                        except ValueError as exc:
                            raise InvalidParamsError(str(exc)) from exc
                    return res
                if action == "reset_to_base":
                    self.unload_vram()
                    from v3.store import connection
                    default_critic, default_reranker = lora_retrain._default_kb_paths()
                    suite_dir = params.get("suite_dir") or lora_retrain._active_user_suite_dir()
                    critic_path = params.get("critic_path") or default_critic
                    reranker_path = params.get("reranker_path") or default_reranker
                    with connection(lora_retrain._active_v3_db_path()) as con:
                        try:
                            res = lora_retrain.reset_to_base(
                                suite_dir=suite_dir,
                                critic_path=critic_path,
                                reranker_path=reranker_path,
                                base_suite_dir=params.get("base_suite_dir"),
                                con=con,
                            )
                        except ValueError as exc:
                            raise InvalidParamsError(str(exc)) from exc
                    return res

                # action == "train"
                device = params.get("device") or "auto"
                if device not in ("auto", "cpu", "cuda"):
                    raise InvalidParamsError(f"invalid device: {device!r}")
                only = params.get("only")
                if only is not None and only not in tuple(lora_retrain.TASKS):
                    raise InvalidParamsError(f"invalid only: {only!r}")
                self.unload_vram()
                train_kwargs = dict(
                    no_near_copies=bool(params.get("no_near_copies", False)),
                    fresh=bool(params.get("fresh", False)),
                    only=only,
                    skip_dpo=bool(params.get("skip_dpo", False)),
                    force=bool(params.get("force", False)),
                    json_progress=False,
                    progress_cb=progress_cb,
                    scan_roots=params.get("scan_roots"),
                    comfy_db=params.get("comfy_db"),
                    extra_prompts=params.get("extra_prompts"),
                    suite_dir=params.get("suite_dir"),
                )
                for int_key in (
                    "sim_n",
                    "min_split_rows",
                    "min_dpo_pairs",
                    "min_critic_keep",
                    "min_critic_trash",
                    "min_critic_total",
                ):
                    if params.get(int_key) is not None:
                        train_kwargs[int_key] = _coerce_int(params.get(int_key), int_key, min_val=1)
                try:
                    if device == "auto":
                        prior_fb = self._get_cuda_fallback_reason()
                        if prior_fb is not None:
                            if progress_cb is not None:
                                progress_cb(0.0, f"DEVICE {CUDA_FALLBACK_DEVICE_LABEL}")
                            res = lora_retrain.train_run(device="cpu", **train_kwargs)
                            if isinstance(res, dict):
                                res["device"] = CUDA_FALLBACK_DEVICE_LABEL
                                if isinstance(res.get("metrics"), dict):
                                    res["metrics"]["device"] = CUDA_FALLBACK_DEVICE_LABEL
                            return res
                        try:
                            res = lora_retrain.train_run(device="auto", **train_kwargs)
                            if isinstance(res, dict) and res.get("cuda_fallback_reason"):
                                self._set_cuda_fallback_reason(res["cuda_fallback_reason"])
                            return res
                        except (RuntimeError, AssertionError) as exc:
                            self._handle_cuda_fallback(exc, "run_lora_retrain")
                            if progress_cb is not None:
                                progress_cb(0.0, f"DEVICE {CUDA_FALLBACK_DEVICE_LABEL}")
                            res = lora_retrain.train_run(device="cpu", **train_kwargs)
                            if isinstance(res, dict):
                                res["device"] = CUDA_FALLBACK_DEVICE_LABEL
                                if isinstance(res.get("metrics"), dict):
                                    res["metrics"]["device"] = CUDA_FALLBACK_DEVICE_LABEL
                            return res
                    return lora_retrain.train_run(device=device, **train_kwargs)
                except ValueError as exc:
                    raise InvalidParamsError(str(exc)) from exc
                finally:
                    self.unload_vram()
        finally:
            self._end_busy()

    def run_lora_lm(self, params):
        from v3 import lora_lm

        action = params.get("action")
        if action not in ("build", "train-all", "eval"):
            raise InvalidParamsError(f"invalid lora_lm action: {action}")

        self._begin_busy()
        try:
            with self._lock:
                if action in ("train-all", "eval"):
                    self.unload_vram()
                try:
                    if action == "build":
                        lora_lm.build_suite()
                    elif action == "train-all":
                        lora_lm.train_all()
                    else:
                        lora_lm.evaluate_suite()
                finally:
                    if action in ("train-all", "eval"):
                        self.unload_vram()
                return {"ok": True, "action": action}
        finally:
            self._end_busy()

    def run_failure_ml(self, params):
        from v3 import failure_ml
        from v3.store import default_kb_paths, resolve_kb_read_path

        action = params.get("action")
        if action not in ("score", "fit", "eval"):
            raise InvalidParamsError(f"invalid failure_ml action: {action}")

        self._begin_busy()
        try:
            with self._lock:
                if action == "score":
                    prompts = _parse_prompts_tags(params.get("prompts"))
                    model_path = params.get("model_path") or resolve_kb_read_path(
                        "failure_ml.pt", fallback_path=failure_ml.MODEL_PATH
                    )
                    key = (model_path, _mtime_of(model_path))
                    if self._critic is None or self._critic_key != key:
                        self._critic = failure_ml.FailurePreferenceCritic(model_path)
                        self._critic_key = key
                        self._critic_label = "FailurePreferenceCritic(cpu)"
                        self._refresh_labels_locked()
                    return {"scores": self._critic.score_batch(prompts)}

                self.unload_vram()
                try:
                    if action == "fit":
                        default_critic, _ = default_kb_paths()
                        out_path = params.get("out_path") or default_critic
                        failure_ml.fit_all(out_path=out_path)
                    else:
                        failure_ml.evaluate_offline()
                finally:
                    self.unload_vram()
                return {"ok": True, "action": action}
        finally:
            self._end_busy()

    def run_qwen_reranker(self, params):
        import torch
        from v3 import qwen_reranker
        from v3.store import default_kb_paths, resolve_kb_read_path

        action = params.get("action")
        if action not in ("score", "status", "fit"):
            raise InvalidParamsError(f"invalid qwen_reranker action: {action}")

        if action == "status":
            rp = params.get("path") or resolve_kb_read_path(
                "qwen_reranker.pt", fallback_path=qwen_reranker.RERANKER_PATH
            )
            cuda_ok = torch.cuda.is_available()
            busy = qwen_reranker.comfy_is_busy() if cuda_ok else False
            w_ok = os.path.exists(qwen_reranker.QWEN_WEIGHTS)
            t_ok = os.path.isdir(qwen_reranker.QWEN_TOKENIZER)
            r_ok = bool(rp) and os.path.exists(rp)
            return {
                "available": bool(cuda_ok and w_ok and t_ok and r_ok and not busy),
                "comfy_busy": busy,
                "cuda_available": cuda_ok,
                "weights_exist": w_ok,
                "tokenizer_exist": t_ok,
                "reranker_exist": r_ok,
            }

        self._begin_busy()
        try:
            with self._lock:
                if action == "score":
                    prompts = _parse_prompts_tags(params.get("prompts"))
                    rp = params.get("path") or resolve_kb_read_path(
                        "qwen_reranker.pt", fallback_path=qwen_reranker.RERANKER_PATH
                    )
                    dev = params.get("device") or ("cuda" if torch.cuda.is_available() else "cpu")
                    if dev not in ("cpu", "cuda"):
                        raise InvalidParamsError(f"invalid device: {dev!r}")
                    batch_size = _coerce_int(params.get("batch_size"), "batch_size", default=32, min_val=1)
                    key = (dev, rp, _mtime_of(rp))
                    if self._qwen is None or self._qwen_key != key:
                        if self._qwen is not None:
                            old_qw, self._qwen, self._qwen_key, self._qwen_label = (
                                self._qwen, None, None, None
                            )
                            self._refresh_labels_locked()
                            old_qw.close()
                        self._qwen = qwen_reranker.QwenReranker(path=rp, device=dev)
                        self._qwen_key = key
                        self._qwen_label = f"QwenReranker({dev})"
                        self._refresh_labels_locked()
                    return {"scores": self._qwen.score_batch(prompts, batch_size=batch_size)}

                # action == "fit"
                epochs = _coerce_int(params.get("epochs"), "epochs", default=16, min_val=1)
                dev = params.get("device") or "auto"
                if dev not in ("auto", "cpu", "cuda"):
                    raise InvalidParamsError(f"invalid device: {dev!r}")
                _, default_reranker = default_kb_paths()
                out_path = params.get("out_path") or default_reranker
                current_path = params.get("current_path") or default_reranker
                self.unload_vram()
                try:
                    res = qwen_reranker.fit_qwen_reranker_staged(
                        out_path,
                        extra_rows=params.get("extra_rows"),
                        current_path=current_path,
                        device=dev,
                        epochs=epochs,
                        db_path=params.get("db_path"),
                    )
                    return res
                finally:
                    self.unload_vram()
        finally:
            self._end_busy()

    def run_pixai_eval(self, params):
        from v3 import pixai_eval

        action = params.get("action")
        if action not in ("tag", "eval"):
            raise InvalidParamsError(f"invalid pixai_eval action: {action}")

        self._begin_busy()
        try:
            with self._lock:
                self.unload_vram()
                try:
                    if action == "tag":
                        pixai_eval.run_pixai_tagging()
                    else:
                        pixai_eval.evaluate_comparison()
                finally:
                    self.unload_vram()
                return {"ok": True, "action": action}
        finally:
            self._end_busy()

    def run_gen(self, params):
        import torch
        from v3.gen import Gen

        n = _coerce_int(params.get("n"), "n", default=8, min_val=1)
        cast = params.get("cast")
        if cast not in (None, "solo", "pair"):
            raise InvalidParamsError(f"invalid cast: {cast}")
        seed = _coerce_int(params.get("seed"), "seed", default=1)
        algo = params.get("algo", "base")
        if algo not in ("base", "r8"):
            raise InvalidParamsError(f"invalid gen algo: {algo}")
        model_dir = params.get("model_dir")
        device_req = params.get("device") or "auto"
        if device_req not in ("auto", "cpu", "cuda"):
            raise InvalidParamsError(f"invalid device: {device_req!r}")

        self._begin_busy()
        try:
            with self._lock:
                from v3.lm import OUT as DEFAULT_LM_DIR
                eff_dir = model_dir or DEFAULT_LM_DIR

                def _exec_gen(target_dev, device_label_override=None):
                    key = (target_dev, eff_dir, _mtime_of(os.path.join(eff_dir, "best.pt")))
                    if self._gen is None or self._gen_key != key:
                        if self._gen is not None:
                            old_gn, self._gen, self._gen_key, self._gen_label = (
                                self._gen, None, None, None
                            )
                            self._refresh_labels_locked()
                            if hasattr(old_gn, "close"):
                                old_gn.close()
                        self._gen = Gen(random.Random(seed), device=target_dev, model_dir=model_dir)
                        self._gen_key = key
                        self._gen_label = f"Gen({self._gen.dev})"
                        self._refresh_labels_locked()

                    g = self._gen
                    g.rng = random.Random(seed)
                    g.set_algo(algo)
                    prompts = []
                    plans = []
                    for _ in range(n):
                        T = g.one(cast)
                        prompts.append(", ".join(T))
                        plans.append(dict(g.last.get("plan") or {}))
                    return {
                        "prompts": prompts,
                        "plans": plans,
                        "device": device_label_override or str(g.dev),
                        "algo": algo,
                    }

                if device_req == "auto":
                    if self._get_cuda_fallback_reason() is not None:
                        return _exec_gen("cpu", device_label_override=CUDA_FALLBACK_DEVICE_LABEL)
                    cand_dev = "cpu"
                    try:
                        cand_dev = "cuda" if torch.cuda.is_available() else "cpu"
                        return _exec_gen(cand_dev)
                    except (RuntimeError, AssertionError) as exc:
                        if cand_dev != "cuda" and "cuda" not in (str(exc) or "").lower():
                            raise
                        self._handle_cuda_fallback(exc, "run_gen")
                        return _exec_gen("cpu", device_label_override=CUDA_FALLBACK_DEVICE_LABEL)

                if device_req == "cuda" and not torch.cuda.is_available():
                    raise RuntimeError("CUDA requested, but PyTorch CUDA is unavailable")
                return _exec_gen(device_req)
        finally:
            self._end_busy()


_NATIVE_PREIMPORTED = False


def _preimport_native_libs():
    """Import heavy native extensions (numpy/torch/safetensors/tokenizers) and v3 submodules
    on the main thread before ThreadPoolExecutor executes ML tasks so Windows DllMain /
    OpenBLAS / Python import locks never deadlock inside a background worker thread."""
    global _NATIVE_PREIMPORTED
    if _NATIVE_PREIMPORTED:
        return
    _NATIVE_PREIMPORTED = True
    for mod in (
        "numpy",
        "torch",
        "safetensors",
        "safetensors.torch",
        "tokenizers",
        "PIL.Image",
        "v3.store",
        "v3.failure_ml",
        "v3.qwen_reranker",
        "v3.lora_lm",
        "v3.lora_produce",
        "v3.lora_retrain",
        "v3.produce",
        "v3.gen",
        "v3.pixai_eval",
    ):
        try:
            __import__(mod)
        except Exception:
            pass


class MLWorkerServer:
    """Newline-delimited JSON-RPC 2.0 server dispatching fast control methods & queued ML work."""

    def __init__(self, proto_io, idle_unload_secs=120.0):
        self.io = proto_io
        self.manager = ModelManager(idle_unload_secs=idle_unload_secs)
        self.executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="ml-worker-gpu")
        self._in_flight = set()
        self._in_flight_lock = threading.Lock()
        self._stop_event = threading.Event()

    def _track_future(self, fut):
        with self._in_flight_lock:
            self._in_flight.add(fut)

        def _done(f):
            with self._in_flight_lock:
                self._in_flight.discard(f)

        fut.add_done_callback(_done)

    def _wait_in_flight(self):
        with self._in_flight_lock:
            futs = list(self._in_flight)
        for fut in futs:
            try:
                fut.result()
            except Exception:
                pass

    def _dispatch_heavy(self, req_id, has_id, method, params):
        def _progress(pct, stage):
            if has_id:
                self.io.send_progress(req_id, pct, stage)

        def _run():
            try:
                if method in ("lora_produce", "produce"):
                    res = self.manager.run_lora_produce(params, progress_cb=_progress)
                elif method == "lora_retrain":
                    res = self.manager.run_lora_retrain(params, progress_cb=_progress)
                elif method == "lora_lm":
                    res = self.manager.run_lora_lm(params)
                elif method == "failure_ml":
                    res = self.manager.run_failure_ml(params)
                elif method == "qwen_reranker":
                    res = self.manager.run_qwen_reranker(params)
                elif method == "pixai_eval":
                    res = self.manager.run_pixai_eval(params)
                elif method == "gen":
                    res = self.manager.run_gen(params)
                elif method == "unload_vram":
                    res = self.manager.unload_vram()
                else:
                    if has_id:
                        self.io.send_error(req_id, JSONRPC_METHOD_NOT_FOUND, f"Method not found: {method}")
                    return
                if has_id:
                    self.io.send_result(req_id, res)
            except InvalidParamsError as exc:
                if has_id:
                    self.io.send_error(req_id, JSONRPC_INVALID_PARAMS, str(exc))
            except SystemExit as exc:
                if has_id:
                    self.io.send_error(
                        req_id,
                        JSONRPC_INTERNAL_ERROR,
                        f"SystemExit: {exc}",
                        data={"traceback": traceback.format_exc()},
                    )
            except Exception as exc:
                if has_id:
                    self.io.send_error(
                        req_id,
                        JSONRPC_INTERNAL_ERROR,
                        str(exc) or type(exc).__name__,
                        data={"traceback": traceback.format_exc()},
                    )

        fut = self.executor.submit(_run)
        self._track_future(fut)

    def handle_line(self, raw_line):
        line = raw_line.strip()
        if not line:
            return
        try:
            req = json.loads(line)
        except Exception as exc:
            self.io.send_error(None, JSONRPC_PARSE_ERROR, f"Parse error: {exc}")
            return

        if not isinstance(req, dict) or req.get("jsonrpc") != "2.0" or not isinstance(req.get("method"), str) or not req["method"]:
            err_id = req.get("id") if isinstance(req, dict) and isinstance(req.get("id"), (str, int, type(None))) else None
            self.io.send_error(err_id, JSONRPC_INVALID_REQUEST, "Invalid Request")
            return

        has_id = "id" in req
        req_id = req.get("id")
        method = req["method"]
        params = req.get("params")
        if params is None:
            params = {}
        elif not isinstance(params, dict):
            if has_id:
                self.io.send_error(req_id, JSONRPC_INVALID_PARAMS, "Invalid params: expected JSON object")
            return

        if method == "ping":
            if has_id:
                self.io.send_result(req_id, {"ok": True, "pid": os.getpid()})
            return

        if method == "status":
            if has_id:
                self.io.send_result(req_id, self.manager.status())
            return

        if method == "shutdown":
            self._stop_event.set()
            self._wait_in_flight()
            self.manager.stop_watchdog()
            self.manager.unload_vram()
            try:
                from v3.store import close_all
                close_all()
            except Exception as exc:
                print(f"! store.close_all error on shutdown: {exc}", file=sys.stderr, flush=True)
            if has_id:
                self.io.send_result(req_id, {"ok": True, "shutdown": True})
            return

        known_heavy = {
            "lora_produce",
            "produce",
            "lora_retrain",
            "lora_lm",
            "failure_ml",
            "qwen_reranker",
            "pixai_eval",
            "gen",
            "unload_vram",
        }
        if method not in known_heavy:
            if has_id:
                self.io.send_error(req_id, JSONRPC_METHOD_NOT_FOUND, f"Method not found: {method}")
            return

        if method != "unload_vram":
            _preimport_native_libs()
        self._dispatch_heavy(req_id, has_id, method, params)

    def serve(self, stdin_stream):
        self.manager.start_watchdog()
        try:
            while not self._stop_event.is_set():
                line = stdin_stream.readline()
                if not line:
                    break
                self.handle_line(line)
        finally:
            self._wait_in_flight()
            self.manager.stop_watchdog()
            self.manager.unload_vram()
            self.executor.shutdown(wait=True)
            try:
                from v3.store import close_all
                close_all()
            except Exception:
                pass


def main(argv=None):
    # Isolate OS FD 1 BEFORE importing torch or v3 submodules.
    proto_io = ProtoIO.from_isolated_stdio()
    default_idle = float(os.environ.get("COMFYVIEW_IDLE_UNLOAD_SECS", "120"))
    ap = argparse.ArgumentParser(description="Resident PyTorch JSON-RPC 2.0 ML Worker")
    ap.add_argument("--idle-unload-secs", type=float, default=default_idle,
                    help="Seconds of idle time before auto-unloading GPU models (0 disables)")
    args = ap.parse_args(argv)

    server = MLWorkerServer(proto_io, idle_unload_secs=args.idle_unload_secs)
    try:
        server.serve(sys.stdin)
    finally:
        proto_io.close()


if __name__ == "__main__":
    main()
