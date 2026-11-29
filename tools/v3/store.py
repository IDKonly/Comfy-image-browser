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
import hashlib
import json
import os
import re
import sqlite3
import time

HERE = os.path.dirname(os.path.abspath(__file__))
DATA = os.path.join(os.environ.get("APPDATA", HERE), "com.kill9.comfyview", "preference-lab", "v3")
DB = os.path.join(DATA, "v3.sqlite")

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


def connect(path=DB):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    con = sqlite3.connect(path, timeout=60, isolation_level=None)
    con.execute("PRAGMA journal_mode=WAL")
    con.execute("PRAGMA synchronous=NORMAL")
    con.execute("PRAGMA foreign_keys=ON")
    con.executescript(SCHEMA)
    return con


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
    """`with batch(con):` one transaction; committed whole or not at all."""

    def __init__(self, con):
        self.con = con

    def __enter__(self):
        self.con.execute("BEGIN IMMEDIATE")
        return self.con

    def __exit__(self, kind, *_):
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
