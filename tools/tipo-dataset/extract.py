"""Build the TIPO fine-tuning set: flattened prompt minus the graph's boilerplate.

The graph names the decoration -- "Quality prompt", "Base / Artist Prompt" and the
negatives are separate, separately titled nodes -- so it can say exactly which tags were
pasted onto every image alike. It cannot always say what the *content* was: the screened
pool feeds tags in at runtime from a file, so the graph keeps only the file path while
the resolved tag set survives in the flattened prompt the index already stores.

So: read the content from the flattened prompt, and use the graph to subtract precisely
the strings the boilerplate nodes contributed. No frequency thresholds, no guessing.
"""
import sqlite3, os, json, collections, argparse, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pngmeta import read_meta
from normalize import tags_of
import taglists as T

DB = os.environ.get("COMFYVIEW_DB",
    os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\", "/"))
POOLS = {
    "screened": ("tag screening", "896x1152"),   # danbooru tag sets chosen by taste
    "preferred": ("_keep",),                     # results worth keeping
    "rejected": ("_trash",),                     # results thrown away
}
# Node titles whose text decorates every image alike. This is the workflow's own
# labelling, which is why it needs no threshold. Negative-prompt nodes are deliberately
# absent: they are a separate conditioning stream, and subtracting them would strip
# real content -- this corpus negates `halo`, which is also a tag on thousands of the
# pictures themselves.
BOILERPLATE_TITLE = ("quality", "artist")
TEXT_KEYS = ("text", "populated_text")


def pool_paths():
    c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
    out = collections.defaultdict(list)
    for path, folder, prompt in c.execute("select path, folder, prompt from images"):
        if not prompt:
            continue
        f = folder.lower()
        for name, keys in POOLS.items():
            if any(k in f for k in keys):
                out[name].append((path, prompt))
                break
    return out


def boilerplate_tags(graph):
    """Every tag the decoration nodes contributed to this image."""
    tags = set()
    for node in graph.values():
        title = (node.get("_meta") or {}).get("title", "").lower()
        if not any(d in title for d in BOILERPLATE_TITLE):
            continue
        for key in TEXT_KEYS:
            v = (node.get("inputs") or {}).get(key)
            if isinstance(v, str) and v.strip():
                tags.update(tags_of(v))
    return tags


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--out", default="dataset.jsonl")
    args = ap.parse_args()

    stats = collections.Counter()
    removed = collections.Counter()
    cat_total = collections.Counter()
    seen, kept = set(), 0

    with open(args.out, "w", encoding="utf-8") as fh:
        for pool, items in pool_paths().items():
            if args.limit:
                items = items[:args.limit]
            for path, prompt in items:
                if not os.path.exists(path):
                    stats[f"{pool}:missing"] += 1
                    continue
                try:
                    graph = json.loads(read_meta(path)["prompt"])
                except Exception:
                    stats[f"{pool}:no_graph"] += 1
                    continue
                boiler = boilerplate_tags(graph)
                cats = collections.defaultdict(list)
                order = set()
                for tag in tags_of(prompt):
                    if tag in order:
                        continue
                    if tag in boiler:
                        removed[f"node:{tag}"] += 1
                        continue
                    if tag in T.DROP:
                        removed[f"list:{tag}"] += 1
                        continue
                    order.add(tag)
                    cats[T.category(tag)].append(tag)
                if len(order) < 8:
                    stats[f"{pool}:too_short"] += 1
                    continue
                sig = (pool, tuple(sorted(order)))
                if sig in seen:
                    stats[f"{pool}:duplicate"] += 1
                    continue
                seen.add(sig)
                for c, v in cats.items():
                    cat_total[c] += len(v)
                fh.write(json.dumps({"pool": pool, "path": path, **cats},
                                    ensure_ascii=False) + "\n")
                kept += 1
                stats[f"{pool}:kept"] += 1

    print(json.dumps({
        "kept": kept,
        "stats": dict(stats),
        "tags_per_category": dict(cat_total),
        "most_removed": removed.most_common(25),
    }, indent=2, ensure_ascii=False).encode("ascii", "replace").decode())


if __name__ == "__main__":
    main()
