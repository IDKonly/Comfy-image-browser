"""Shared loading for the review POCs (2026-10-14): every user-sorted eval picture with its prompt, reading, slot."""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(os.path.dirname(HERE))
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]
from v3.store import connect, tags_of  # noqa: E402

NSFW = ("nude", "sex", "penis", "nipples", "pussy", "completely nude", "cum", "vaginal", "fellatio", "paizuri",
        "handjob", "anus")


def eval_rows(con=None):
    con = con or connect()
    jobs = {}
    for pl, in con.execute("SELECT payload FROM job WHERE kind = 'render'"):
        p = json.loads(pl)
        jobs[p["name"] + ".png"] = p
    out = []
    for rid, src, f, text, tg, lab in con.execute(
            """SELECT r.id, r.source, r.file, p.text, t.tags, l.value FROM render r JOIN prompt p ON p.id = r.prompt_id
               JOIN tagger t ON t.render_id = r.id JOIN label l ON l.render_id = r.id AND l.source = 'user:eval'
               WHERE r.source LIKE 'eval:%'"""):
        p = jobs[os.path.basename(f)]
        T = tags_of(text)
        out.append({"render": rid, "round": p["round"], "slot": p["slot"], "arm": p["arm"], "draw": p.get("draw", 0),
                    "cast": p["cast"], "seed": p["seed"], "text": text, "T": T, "seen": json.loads(tg), "file": f,
                    "y": int(lab == "trash"), "nsfw": any(t in T for t in NSFW)})
    return out


def label_rows(con=None):
    """Every user-labelled picture with a reading (week1 feed/batch and the eval rounds)."""
    con = con or connect()
    out = []
    for rid, src, f, text, tg, lab in con.execute(
            """SELECT r.id, r.source, r.file, p.text, t.tags, l.value FROM render r JOIN prompt p ON p.id = r.prompt_id
               JOIN tagger t ON t.render_id = r.id JOIN label l ON l.render_id = r.id
               WHERE l.source IN ('user:eval', 'user:batch', 'user:feed')"""):
        T = tags_of(text)
        out.append({"render": rid, "set": src.split(":")[1] if src.startswith("eval") else "week1", "T": T,
                    "seen": json.loads(tg), "y": int(lab == "trash"), "pair": "1boy" in T, "text": text, "file": f})
    return out
