"""Detect what to strip before training: pasted constant blocks and steering
directives. Prints candidates for review; removes nothing on its own."""
import sqlite3, collections, sys, io, os, json
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from normalize import split_tags

DB = os.environ.get("COMFYVIEW_DB",
    os.path.expandvars(r"$APPDATA/com.kill9.comfyview/.image_manager_v2.db").replace("\\", "/"))

# Folder-name patterns that mark the two curated pools.
PREFERRED = ("_keep",)                      # kept for the result
SCREENED = ("tag screening", "896x1152")    # danbooru tag sets chosen by taste


def load():
    c = sqlite3.connect(f"file:{DB}?mode=ro", uri=True)
    pools = {"A_screened": {}, "B_preferred": {}}
    for folder, prompt in c.execute(
            "select folder, prompt from images where prompt is not null and prompt != ''"):
        f = folder.lower()
        if any(k in f for k in PREFERRED):
            pools["B_preferred"][prompt] = None
        elif any(k in f for k in SCREENED):
            pools["A_screened"][prompt] = None
    return {k: list(v) for k, v in pools.items()}


def analyse(prompts):
    df = collections.Counter()          # tag -> prompts containing it
    weighted = collections.Counter()    # tag -> prompts where it carried emphasis
    where = collections.defaultdict(list)
    for i, p in enumerate(prompts):
        seen = {}
        for tag, w in split_tags(p):
            seen[tag] = seen.get(tag, False) or w
        for tag, w in seen.items():
            df[tag] += 1
            weighted[tag] += bool(w)
            where[tag].append(i)
    return df, weighted, where


def blocks(df, where, n, min_share=0.02):
    """Tags appearing in exactly the same prompts are a copy-pasted block."""
    sig = collections.defaultdict(list)
    for tag, c in df.items():
        if c >= n * min_share:
            sig[hash(tuple(where[tag]))].append(tag)
    out = [(df[g[0]], g) for g in sig.values() if len(g) > 1]
    return sorted(out, reverse=True)


def main():
    out = io.StringIO()
    pools = load()
    summary = {}
    for name, prompts in pools.items():
        n = len(prompts)
        df, weighted, where = analyse(prompts)
        out.write(f"\n{'='*72}\n{name}: {n} distinct prompts, {len(df)} tags\n{'='*72}\n")

        out.write("\n-- pasted blocks (identical prompt-set signature) --\n")
        for count, group in blocks(df, where, n)[:15]:
            out.write(f"  {count:6d} ({count/n:6.1%})  {', '.join(sorted(group))}\n")

        out.write("\n-- near-constant single tags (>=80% of prompts) --\n")
        for tag, c in df.most_common():
            if c / n >= 0.80:
                out.write(f"  {c:6d} ({c/n:6.1%})  {tag}\n")

        out.write("\n-- steering directives (>=90% of uses carried emphasis) --\n")
        cands = [(c, t) for t, c in df.items()
                 if c >= n * 0.005 and weighted[t] / c >= 0.90]
        for c, t in sorted(cands, reverse=True)[:25]:
            out.write(f"  {c:6d} ({c/n:6.1%})  {t}\n")
        summary[name] = {"prompts": n, "tags": len(df)}

    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "report.txt")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(out.getvalue())
    print(json.dumps(summary, indent=2))
    print("report ->", path)
    sys.stdout.write(out.getvalue().encode("ascii", "replace").decode())


if __name__ == "__main__":
    main()
