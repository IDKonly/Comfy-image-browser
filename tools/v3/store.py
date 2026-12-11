"""The event store: every prompt, every picture, every judgement and every choice of the user, in one SQLite
file (the v3 architecture, 2026-10-13). Written in WAL mode, in short transactions, so a PC switched off
half-way loses at most the batch in flight and never a written one.

Tables
  prompt    one row a distinct prompt text (id = sha1 of the text)
  render    one row a picture: prompt, seed, workflow, where it came from, its file
  tagger    the tagger's full reading of a picture (every tag at 0.05 and over), by tagger name
  label     what decided a picture: the loop's judge, the user's _Keep/_Trash, a human batch
  job       the work queue (jobs.py): idempotent, resumable
"""
import atexit
from contextlib import contextmanager
import hashlib
import json
import os
import re
import sqlite3
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def _active_app_data_dir():
    app_data = os.environ.get("COMFYVIEW_APP_DATA_DIR", "").strip()
    appdata = os.environ.get("APPDATA", "").strip()
    if app_data:
        same_as_roaming = bool(
            appdata
            and os.path.normcase(os.path.abspath(app_data)) == os.path.normcase(os.path.abspath(appdata))
            and os.path.basename(os.path.normpath(app_data)).lower() != "com.kill9.comfyview"
        )
        if not same_as_roaming:
            return app_data
    if appdata:
        return os.path.join(appdata, "com.kill9.comfyview")
    return os.path.join(tempfile.gettempdir(), "com.kill9.comfyview")


def _active_data_dir():
    v3_data = os.environ.get("COMFYVIEW_V3_DATA", "").strip()
    if v3_data:
        return v3_data
    return os.path.join(_active_app_data_dir(), "preference-lab", "v3")


def _candidate_exe_dirs():
    dirs = []
    seen = set()

    def _add(path):
        if not path:
            return
        norm = os.path.normcase(os.path.abspath(path))
        if norm not in seen:
            seen.add(norm)
            dirs.append(os.path.abspath(path))

    for env_key in ("COMFYVIEW_LEXICON_BIN", "COMFYVIEW_LAB_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val:
            _add(os.path.dirname(val))
    tools_env = os.environ.get("COMFYVIEW_TOOLS_DIR", "").strip()
    if tools_env:
        parent = os.path.dirname(os.path.normpath(tools_env))
        _add(parent)
        if os.path.basename(parent).lower() == "ai-composer":
            _add(os.path.dirname(parent))
    tools_here = os.path.dirname(HERE)
    parent_here = os.path.dirname(tools_here)
    _add(parent_here)
    if os.path.basename(parent_here).lower() == "ai-composer":
        _add(os.path.dirname(parent_here))
    return dirs


def _candidate_tools_dirs():
    dirs = []
    seen = set()

    def _add(path):
        if not path:
            return
        norm = os.path.normcase(os.path.abspath(path))
        if norm not in seen:
            seen.add(norm)
            dirs.append(os.path.abspath(path))

    tools_env = os.environ.get("COMFYVIEW_TOOLS_DIR", "").strip()
    if tools_env:
        _add(tools_env)
    _add(os.path.dirname(HERE))
    return dirs


def resolve_danbooru_csv_path(explicit_fallback=None):
    """Resolve `danbooru.csv` read-only with user copy winning over bundled fallbacks:
    `<app_data_dir>/tags/danbooru.csv` -> `explicit_fallback` -> `COMFYVIEW_BUNDLED_DANBOORU_CSV`
    -> `<exe_dir>/ai-composer/tags/danbooru.csv` -> `<exe_dir>/tags/danbooru.csv`
    -> `<app_data_dir>/ai-composer/tags/danbooru.csv` -> `<tools_dir>/v3/kb/danbooru.csv`."""
    app_data = _active_app_data_dir()
    cands = [os.path.join(app_data, "tags", "danbooru.csv")]
    if explicit_fallback:
        cands.append(str(explicit_fallback))
    env_csv = os.environ.get("COMFYVIEW_BUNDLED_DANBOORU_CSV", "").strip()
    if env_csv:
        cands.append(env_csv)
    for exe_dir in _candidate_exe_dirs():
        cands.append(os.path.join(exe_dir, "ai-composer", "tags", "danbooru.csv"))
        cands.append(os.path.join(exe_dir, "tags", "danbooru.csv"))
    cands.append(os.path.join(app_data, "ai-composer", "tags", "danbooru.csv"))
    for tools_dir in _candidate_tools_dirs():
        cands.append(os.path.join(tools_dir, "v3", "kb", "danbooru.csv"))
    for p in cands:
        if p and os.path.isfile(p):
            return p
    return ""


def _is_valid_suite_dir(path):
    return (
        bool(path)
        and os.path.isfile(os.path.join(path, "best.pt"))
        and os.path.isfile(os.path.join(path, "corpus.json"))
    )


def resolve_base_suite_dir(explicit_base_dir=None):
    """Resolve the immutable read-only Danbooru `base_suite` directory:
    `explicit_base_dir` -> `COMFYVIEW_BASE_SUITE_DIR` -> `<exe_dir>/ai-composer/base_suite`
    -> `<exe_dir>/base_suite` -> `<app_data_dir>/ai-composer/base_suite` -> `<tools_dir>/v3/base_suite`."""
    app_data = _active_app_data_dir()
    cands = []
    if explicit_base_dir:
        cands.append(str(explicit_base_dir))
    env_base = os.environ.get("COMFYVIEW_BASE_SUITE_DIR", "").strip()
    if env_base:
        cands.append(env_base)
    for exe_dir in _candidate_exe_dirs():
        cands.append(os.path.join(exe_dir, "ai-composer", "base_suite"))
        cands.append(os.path.join(exe_dir, "base_suite"))
    cands.append(os.path.join(app_data, "ai-composer", "base_suite"))
    for tools_dir in _candidate_tools_dirs():
        cands.append(os.path.join(tools_dir, "v3", "base_suite"))
    for d in cands:
        if _is_valid_suite_dir(d):
            return d
    return ""


def resolve_active_suite_dir(user_suite_dir=None, explicit_base_dir=None):
    """Return `(suite_dir, is_base)`: user `<data_dir>/lm_lora_suite` when populated,
    falling back read-only to `base_suite` when user suite is absent."""
    user_suite = user_suite_dir or os.path.join(_active_data_dir(), "lm_lora_suite")
    if _is_valid_suite_dir(user_suite):
        return user_suite, False
    base_dir = resolve_base_suite_dir(explicit_base_dir=explicit_base_dir)
    if base_dir:
        return base_dir, True
    return user_suite, False


DATA = _active_data_dir()
DB = os.environ.get("COMFYVIEW_V3_DB") or os.path.join(DATA, "v3.sqlite")


def is_isolated_data_env():
    if os.environ.get("COMFYVIEW_V3_DATA", "").strip() or os.environ.get("COMFYVIEW_APP_DATA_DIR", "").strip():
        return True
    appdata = os.environ.get("APPDATA", "").strip()
    if appdata:
        user_prof = os.environ.get("USERPROFILE", "").strip()
        if not user_prof:
            return True
        expected = os.path.normcase(os.path.abspath(os.path.join(user_prof, "AppData", "Roaming")))
        actual = os.path.normcase(os.path.abspath(appdata))
        if actual != expected:
            return True
    return False


def default_kb_paths():
    kb_dir = os.environ.get("COMFYVIEW_V3_KB", "").strip() or os.path.join(_active_data_dir(), "kb")
    critic_path = os.environ.get("COMFYVIEW_FAILURE_ML_PATH", "").strip() or os.path.join(kb_dir, "failure_ml.pt")
    reranker_path = os.environ.get("COMFYVIEW_RERANKER_PATH", "").strip() or os.path.join(kb_dir, "qwen_reranker.pt")
    return critic_path, reranker_path


def resolve_kb_read_path(filename, fallback_path=None):
    critic_w, reranker_w = default_kb_paths()
    kb_env = os.environ.get("COMFYVIEW_V3_KB", "").strip()
    if filename == "failure_ml.pt":
        iso_p = critic_w
        explicit = os.environ.get("COMFYVIEW_FAILURE_ML_PATH", "").strip()
        repo_p = explicit or (os.path.join(kb_env, "failure_ml.pt") if kb_env else None) or fallback_path or os.path.join(HERE, "kb", "failure_ml.pt")
    elif filename == "qwen_reranker.pt":
        iso_p = reranker_w
        explicit = os.environ.get("COMFYVIEW_RERANKER_PATH", "").strip()
        repo_p = explicit or (os.path.join(kb_env, "qwen_reranker.pt") if kb_env else None) or fallback_path or os.path.join(HERE, "kb", "qwen_reranker.pt")
    else:
        kb_dir = kb_env or os.path.join(_active_data_dir(), "kb")
        iso_p = os.path.join(kb_dir, filename)
        repo_p = (os.path.join(kb_env, filename) if kb_env else None) or fallback_path or os.path.join(HERE, "kb", filename)
    if os.path.exists(iso_p):
        return iso_p
    return repo_p

SCHEMA = """
CREATE TABLE IF NOT EXISTS prompt (
  id TEXT PRIMARY KEY, text TEXT NOT NULL, n_tags INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS render (
  id TEXT PRIMARY KEY, prompt_id TEXT NOT NULL REFERENCES prompt(id), seed INTEGER NOT NULL,
  workflow TEXT NOT NULL, source TEXT NOT NULL, task TEXT, mode TEXT, file TEXT, made REAL
);
CREATE INDEX IF NOT EXISTS render_prompt ON render(prompt_id);
CREATE INDEX IF NOT EXISTS render_source ON render(source);
CREATE TABLE IF NOT EXISTS tagger (
  render_id TEXT NOT NULL REFERENCES render(id), tagger TEXT NOT NULL, tags TEXT NOT NULL, read REAL,
  PRIMARY KEY (render_id, tagger)
);
CREATE TABLE IF NOT EXISTS label (
  render_id TEXT NOT NULL REFERENCES render(id), source TEXT NOT NULL, value TEXT NOT NULL, at REAL,
  PRIMARY KEY (render_id, source)
);
CREATE TABLE IF NOT EXISTS job (
  id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
  attempts INTEGER NOT NULL DEFAULT 0, beat REAL, result TEXT, made REAL
);
CREATE INDEX IF NOT EXISTS job_kind_status ON job(kind, status);
CREATE TABLE IF NOT EXISTS generated_prompt (
  id TEXT PRIMARY KEY,
  vocab_hash TEXT NOT NULL,
  text TEXT NOT NULL,
  cast TEXT NOT NULL,
  arm TEXT NOT NULL,
  w_ts REAL,
  w_keep REAL,
  w_fail REAL,
  novel_bonus REAL,
  character_lock TEXT,
  made REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS gen_vocab_hash ON generated_prompt(vocab_hash);
CREATE TABLE IF NOT EXISTS sorted_folder (
  path TEXT PRIMARY KEY,
  marked_at REAL NOT NULL,
  n_keep INTEGER DEFAULT 0,
  n_pass INTEGER DEFAULT 0,
  n_trash INTEGER DEFAULT 0
);
CREATE TABLE IF NOT EXISTS retrain_history (
  id TEXT PRIMARY KEY,
  created_at REAL NOT NULL,
  status TEXT NOT NULL,
  metrics_json TEXT NOT NULL,
  snapshot_dir TEXT
);
"""


_LOCAL = threading.local()
_INIT_LOCK = threading.Lock()
_INITIALIZED = set()
_REGISTRY_LOCK = threading.Lock()
_ALL_CONNS = {}  # id(con) -> (thread_id, key, con)


def _norm_db_key(path):
    s = str(path)
    if s == ":memory:" or s.startswith("file:"):
        return s
    return os.path.normcase(os.path.abspath(s))


class _ManagedConnection(sqlite3.Connection):
    """Thread-local cached SQLite connection whose `.close()` evicts itself before closing."""

    def close(self):
        if getattr(self, "_v3_closed", False):
            return
        self._v3_closed = True
        key = getattr(self, "_v3_key", None)
        conns = getattr(_LOCAL, "conns", None)
        if conns is not None and key is not None and conns.get(key) is self:
            del conns[key]
        with _REGISTRY_LOCK:
            _ALL_CONNS.pop(id(self), None)
        super().close()


def connect(path=DB):
    key = _norm_db_key(path)
    conns = getattr(_LOCAL, "conns", None)
    if conns is None:
        conns = {}
        _LOCAL.conns = conns
    existing = conns.get(key)
    if existing is not None and not getattr(existing, "_v3_closed", False):
        return existing

    is_memory = key == ":memory:" or key.startswith("file::memory:")
    existed_before = True
    if not is_memory and not str(path).startswith("file:"):
        abs_path = os.path.abspath(str(path))
        parent = os.path.dirname(abs_path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        existed_before = os.path.exists(abs_path) and os.path.getsize(abs_path) > 0

    con = sqlite3.connect(path, timeout=60, isolation_level=None, factory=_ManagedConnection)
    con._v3_key = key
    con._v3_closed = False
    try:
        con.execute("PRAGMA synchronous=NORMAL")
        con.execute("PRAGMA foreign_keys=ON")
        with _INIT_LOCK:
            if not existed_before:
                _INITIALIZED.discard(key)
            if is_memory or key not in _INITIALIZED:
                if not is_memory:
                    con.execute("PRAGMA journal_mode=WAL")
                con.executescript(SCHEMA)
                if not is_memory:
                    _INITIALIZED.add(key)
    except Exception:
        con.close()
        raise

    conns[key] = con
    with _REGISTRY_LOCK:
        _ALL_CONNS[id(con)] = (threading.get_ident(), key, con)
    return con


@contextmanager
def connection(path=DB):
    key = _norm_db_key(path)
    conns = getattr(_LOCAL, "conns", None) or {}
    existing = conns.get(key)
    borrowed = existing is not None and not getattr(existing, "_v3_closed", False)
    con = existing if borrowed else connect(path)
    try:
        yield con
    finally:
        if not borrowed:
            con.close()


def close_cached(path=None):
    conns = getattr(_LOCAL, "conns", None)
    if not conns:
        return
    if path is None:
        for con in list(conns.values()):
            con.close()
    else:
        key = _norm_db_key(path)
        con = conns.get(key)
        if con is not None:
            con.close()


def close_all():
    tid = threading.get_ident()
    with _REGISTRY_LOCK:
        items = list(_ALL_CONNS.values())
    for owner_tid, _, con in items:
        if owner_tid == tid:
            try:
                con.close()
            except sqlite3.Error:
                pass


atexit.register(close_all)


def sha1(*parts):
    return hashlib.sha1("\x1f".join(str(p) for p in parts).encode("utf-8")).hexdigest()


def tags_of(text):
    return [t.strip() for t in text.split(",") if t.strip()]


def prompt_id(text):
    return sha1(", ".join(tags_of(text)))


def render_id(text, seed, workflow):
    return sha1(prompt_id(text), seed, workflow)


def add_prompt(con, text):
    T = tags_of(text)
    pid = sha1(", ".join(T))
    con.execute("INSERT OR IGNORE INTO prompt(id, text, n_tags) VALUES (?, ?, ?)", (pid, ", ".join(T), len(T)))
    return pid


def add_render(con, text, seed, workflow, source, task=None, mode=None, file=None, made=None):
    pid = add_prompt(con, text)
    rid = sha1(pid, seed, workflow)
    con.execute("INSERT OR IGNORE INTO render(id, prompt_id, seed, workflow, source, task, mode, file, made) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)", (rid, pid, int(seed), workflow, source, task, mode, file, made))
    if file:
        con.execute("UPDATE render SET file = ? WHERE id = ? AND (file IS NULL OR file != ?)", (file, rid, file))
    return rid


def set_label(con, rid, source, value, at=None):
    con.execute("INSERT INTO label(render_id, source, value, at) VALUES (?, ?, ?, ?) "
                "ON CONFLICT(render_id, source) DO UPDATE SET value = excluded.value, at = excluded.at",
                (rid, source, value, at or time.time()))


def set_tagger(con, rid, tagger, tags):
    con.execute("INSERT INTO tagger(render_id, tagger, tags, read) VALUES (?, ?, ?, ?) "
                "ON CONFLICT(render_id, tagger) DO UPDATE SET tags = excluded.tags, read = excluded.read",
                (rid, tagger, json.dumps(tags, ensure_ascii=False, separators=(",", ":")), time.time()))


class batch:
    """`with batch(con):` one transaction (savepoint-reentrant); committed whole or not at all."""

    def __init__(self, con):
        self.con = con
        self._sp = None

    def __enter__(self):
        if self.con.in_transaction:
            self._sp = f"sp_{id(self)}"
            self.con.execute(f"SAVEPOINT {self._sp}")
        else:
            self._sp = None
            self.con.execute("BEGIN IMMEDIATE")
        return self.con

    def __exit__(self, kind, *_):
        if self._sp is not None:
            if kind:
                self.con.execute(f"ROLLBACK TO SAVEPOINT {self._sp}")
            self.con.execute(f"RELEASE SAVEPOINT {self._sp}")
        else:
            self.con.execute("ROLLBACK" if kind else "COMMIT")
        return False


_LORA_RX = re.compile(r"<lora:[^>]+>")
_WEIGHT_RX = re.compile(r":\s*[-+]?\d+(?:\.\d+)?\s*$")


def _balanced_outer_parens(s):
    if len(s) < 2 or s[0] != "(" or s[-1] != ")":
        return False
    depth = 0
    for idx, ch in enumerate(s):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0 and idx < len(s) - 1:
                return False
    return depth == 0


def clean_raw_prompt(raw):
    """Normalize a raw prompt string (including ComfyUI boilerplate, LoRA tags, weights, and escaped parens)
    into clean lowercase space-separated Danbooru tags, preserving valid Danbooru suffixes like `(blue archive)`."""
    if not raw:
        return []
    text = _LORA_RX.sub(" ", str(raw))
    text = re.sub(r"\bBREAK\b", ",", text)
    text = text.replace("\r", ",").replace("\n", ",")
    out = []
    seen = set()
    for part in text.split(","):
        t = part.strip()
        if not t:
            continue
        t = t.replace(r"\(", "(").replace(r"\)", ")")
        while _balanced_outer_parens(t):
            inner = t[1:-1].strip()
            if _WEIGHT_RX.search(inner):
                t = _WEIGHT_RX.sub("", inner).strip()
            elif "(" not in inner or _balanced_outer_parens(inner):
                t = inner
            else:
                break
        if _WEIGHT_RX.search(t) and "(" not in t:
            t = _WEIGHT_RX.sub("", t).strip()
        t = " ".join(t.replace("_", " ").lower().split())
        if t and t not in seen:
            seen.add(t)
            out.append(t)
    return out


def vocab_hash_of(cast, tags, vocab_set):
    """Order-invariant sha1 over (cast, known non-special tags) for matching generated prompts after ComfyUI reordering/quality blocks."""
    core = sorted({t for t in tags if t in vocab_set and not t.startswith("<")})
    return sha1(cast, ",".join(core))


def record_generated_prompts(con, entries):
    """Persist generated prompts into the SQLite ledger (`entries`: dicts with text, cast, vocab_hash, arm, ...)."""
    if not entries:
        return 0
    now = time.time()
    rows = []
    for e in entries:
        text = e["text"]
        pid = prompt_id(text)
        rows.append((
            e.get("id") or sha1(pid, e.get("arm", "exploit"), e.get("made", now), len(rows)),
            e["vocab_hash"],
            text,
            e["cast"],
            e.get("arm", "exploit"),
            e.get("w_ts"),
            e.get("w_keep"),
            e.get("w_fail"),
            e.get("novel_bonus"),
            e.get("character_lock"),
            float(e.get("made") or now),
        ))
    with batch(con):
        con.executemany(
            "INSERT OR IGNORE INTO generated_prompt"
            "(id, vocab_hash, text, cast, arm, w_ts, w_keep, w_fail, novel_bonus, character_lock, made) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rows,
        )
    return len(rows)
