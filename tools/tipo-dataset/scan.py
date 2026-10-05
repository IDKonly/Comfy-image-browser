"""How reliably can the content tags be read straight out of the node graph?"""
import sqlite3, os, json, random, collections, io, sys
from pngmeta import read_meta

DB = os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\", "/")
POOLS = {"A_screened": ("tag screening", "896x1152"), "B_preferred": ("_keep",)}
SAMPLE = int(sys.argv[1]) if len(sys.argv) > 1 else 150

def paths():
    c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
    got = collections.defaultdict(list)
    for path, folder in c.execute("select path, folder from images"):
        f = folder.lower()
        for name, keys in POOLS.items():
            if any(k in f for k in keys):
                got[name].append(path)
                break
    return got

def content_nodes(graph):
    """Nodes that hold prompt text the user actually varies."""
    out = []
    for nid, n in graph.items():
        ins = n.get("inputs") or {}
        if "populated_text" in ins and isinstance(ins["populated_text"], str):
            out.append((nid, (n.get("_meta") or {}).get("title", ""), ins["populated_text"]))
    return out

def main():
    rep = io.StringIO()
    for name, ps in paths().items():
        random.seed(0)
        pick = random.sample(ps, min(SAMPLE, len(ps)))
        stat = collections.Counter()
        titles = collections.Counter()
        leaf_text = collections.defaultdict(collections.Counter)
        for p in pick:
            if not os.path.exists(p):
                stat["missing_file"] += 1; continue
            try:
                t = read_meta(p)
            except Exception:
                stat["unreadable"] += 1; continue
            if "prompt" not in t:
                stat["no_graph"] += 1; continue
            try:
                g = json.loads(t["prompt"])
            except Exception:
                stat["bad_json"] += 1; continue
            cn = content_nodes(g)
            stat["has_graph"] += 1
            stat["wildcard_node" if cn else "no_wildcard_node"] += 1
            for _, title, _ in cn:
                titles[title] += 1
            # every short literal text input, to see which stay constant
            for nid, n in g.items():
                cls = n.get("class_type") or ""
                if "Text Prompt" in cls or "PrimitiveText" in cls or "easy positive" in cls:
                    v = (n.get("inputs") or {}).get("text")
                    if isinstance(v, str):
                        key = f"{(n.get('_meta') or {}).get('title','')}"
                        leaf_text[key][v.strip()[:80]] += 1
        rep.write(f"\n{'='*72}\n{name}: sampled {len(pick)} of {len(ps)}\n{'='*72}\n")
        for k, v in stat.most_common():
            rep.write(f"  {k:20s} {v}\n")
        rep.write(f"  wildcard node titles: {dict(titles)}\n")
        rep.write("\n  -- text nodes: how many distinct values across the sample --\n")
        for title, vals in sorted(leaf_text.items(), key=lambda kv: -sum(kv[1].values())):
            n_uses = sum(vals.values())
            kind = "CONSTANT" if len(vals) == 1 else f"{len(vals)} values"
            top = vals.most_common(1)[0][0]
            rep.write(f"   {title[:34]:34s} used {n_uses:4d}  {kind:12s}  e.g. {top[:70]!r}\n")
    open("scan.txt", "w", encoding="utf-8").write(rep.getvalue())
    print(rep.getvalue().encode("ascii", "replace").decode())

if __name__ == "__main__":
    main()
