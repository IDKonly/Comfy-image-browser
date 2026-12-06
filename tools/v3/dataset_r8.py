"""Active Dataset Expansion (Factor D=1) for Round r8:
  1. Expanded Keep Store + Visual Grounding Back-Translation (from wd-eva02-large-v3 tagger readings on kept renders)
     -> DATA/kept_store_r8.json
  2. Targeted Deficit Mining + Counterfactual Slot-Swapped Bridge Synthesis (from danbooru_pool.jsonl + kept templates)
     -> DATA/danbooru_bridge_r8.json
  3. Contrastive Preference Pairs (same-seed/slot or matched-character (y_keep, y_neg) pairs for DPO margin loss)
     -> DATA/preference_pairs_r6.json (D=0 rounds only: r1..r5, 20261017)
     -> DATA/preference_pairs_r8.json (D=1 all rounds: r1..r7, r6_argon, 20261017)

Usage:
  "E:\\GEMINI workspace\\eg2-venv\\Scripts\\python.exe" -m v3.dataset_r8 build
"""
import argparse
import collections
import csv
import json
import math
import os
import random
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOOLS = os.path.dirname(HERE)
sys.path[:0] = [TOOLS, os.path.normpath(os.path.join(TOOLS, "..", "experiments", "multicast")), os.path.normpath(os.path.join(TOOLS, "..", "experiments", "autoloop"))]

from v3 import scene  # noqa: E402
from v3.danbooru_pool import (  # noqa: E402
    BOOKKEEPING,
    BOOKKEEPING_WORDS,
    CROWD,
    FURRY_WORDS,
    HARM_WORDS,
    MIN_DANBOORU,
    MINORS,
    PER_TAG,
    POOL,
    STYLE,
    STYLE_WORDS,
    VIEWS,
)
from v3.lm import CAST_TAGS, refine_facets, wear_substep  # noqa: E402
from v3.loop import sorted_renders, where  # noqa: E402
from v3.store import DATA, connect, tags_of  # noqa: E402

SKIP_VISUAL = {
    "general", "sensitive", "questionable", "explicit", "1girl", "1boy", "solo", "hetero",
    "simple background", "white background", "transparent background", "gradient background",
    "grey background", "black background", "two-tone background", "virtual youtuber",
    "alternate costume", "alternate hairstyle", "alternate hair length", "official alternate costume",
    "breasts", "large breasts", "medium breasts", "small breasts", "flat chest", "huge breasts",
    "gigantic breasts", "long hair", "short hair", "very long hair", "medium hair", "absurdly long hair",
    "blush", "smile", "open mouth", "looking at viewer",
}


def make_usable_fn():
    from genders import danbooru_dict
    from tag_policy import is_anomaly, is_defect, is_disliked
    kind, _ = danbooru_dict()
    count = {}
    csv_path = os.path.join(os.environ.get("APPDATA") or os.path.expanduser("~"), "com.kill9.comfyview", "tags", "danbooru.csv")
    if os.path.isfile(csv_path):
        with open(csv_path, encoding="utf-8", errors="replace") as f:
            for r in csv.reader(f):
                if len(r) > 2 and r[2].strip().isdigit():
                    count[r[0].strip().replace("_", " ")] = int(r[2])

    def usable(t):
        return not (
            is_defect(t) or is_anomaly(t) or kind.get(t) in (3, 4) or kind.get(t.replace(" ", "_")) in (3, 4)
            or t in STYLE or t in BOOKKEEPING
            or any(w in t for w in STYLE_WORDS)
            or any(w in t for w in FURRY_WORDS)
            or any(w in t for w in BOOKKEEPING_WORDS)
            or any(w in t for w in HARM_WORDS)
            or is_disliked(t)
        )

    return usable, count, is_anomaly


def build_keeps_and_visual_backtranslation(usable, count):
    """Collect kept prompts from all sorted rounds/batches (r4, r5, 20261017, r6_argon, r7) and augment with
    visually grounded variants from wd-eva02-large-v3 tagger readings (p >= 0.58) on kept renders."""
    from treegen import Facets, explicit, rating, step_of
    rounds = ["r4", "r5", "20261017", "r6_argon", "r7"]
    seen = set()
    base_lines = []
    for _, _, cast, text, v in sorted_renders(rounds):
        if v != "keep":
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(text) if t.strip()]
        key = (cast, tuple(T))
        if key not in seen:
            seen.add(key)
            base_lines.append({"cast": cast, "tags": T, "origin": "kept_v3"})

    # Load base vocabulary & facets to filter visual grounding tags to non-character scene tags (step >= 1)
    r6_corpus_path = os.path.join(DATA, "lm_r6_argon", "corpus.json")
    r6_data = json.load(open(r6_corpus_path, encoding="utf-8"))
    known_vocab = {t for t in r6_data["vocab"] if not t.startswith("<")}
    fac = Facets(sorted(known_vocab))
    refine_facets(fac)

    con = connect()
    visual_lines = []
    added_tag_counts = collections.Counter()
    rows = con.execute("""
        SELECT r.id, p.text, r.source, r.file, t.tags, l.value
        FROM render r
        JOIN prompt p ON p.id = r.prompt_id
        JOIN tagger t ON t.render_id = r.id
        LEFT JOIN label l ON l.render_id = r.id AND l.source LIKE 'user:%'
    """).fetchall()

    for _, p_text, r_source, r_file, t_tags, l_val in rows:
        is_keep = (l_val == "keep") or (r_file and where(r_file) == "keep")
        if not is_keep:
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(p_text) if t.strip()]
        S = set(T)
        cast = "pair" if ("1boy" in S or "hetero" in S) else "solo"
        if cast == "solo" and "1girl" not in S:
            continue
        # Ensure kept render is also in base_lines if from v3/week1
        base_key = (cast, tuple(T))
        if base_key not in seen and "week1" not in (r_source or ""):
            seen.add(base_key)
            base_lines.append({"cast": cast, "tags": T, "origin": "kept_store"})

        rt = rating(T)
        sc = scene.Scene.of(T)
        det = json.loads(t_tags)
        cand = []
        for raw_t, prob in det.items():
            if prob < 0.58:
                continue
            t = raw_t.replace("_", " ").strip()
            if t in S or t in SKIP_VISUAL or t in CAST_TAGS:
                continue
            if not usable(t) or count.get(t, 0) < MIN_DANBOORU:
                continue
            if t not in fac.of:
                continue
            f = fac(t)
            st = step_of(rt, f)
            # Never back-translate step 0 (her), accessory step (hair ornaments/glasses), or hair/eye color traits
            step_name = ("her" if st == 0 else "")
            if st == 0 or "comp:character" in f or "identity" in f or "comp:accessory" in f:
                continue
            if ("eyes" in t or "hair" in t or "eyewear" in t or "glasses" in t or "ornament" in t) and t not in (
                "closed eyes", "half-closed eyes", "narrowed eyes", "wide-eyed", "floating hair", "wet hair",
                "messy hair", "windblown hair", "hair over one eye", "hair over shoulder", "adjusting hair",
            ):
                continue
            if rt == "sfw" and explicit(t):
                continue
            cand.append((prob, t))

        if not cand:
            continue
        cand.sort(reverse=True)
        added = []
        for _, t in cand:
            if sc.fits(t):
                sc.add(t)
                added.append(t)
                if len(added) >= 3:
                    break
        if added:
            aug_T = T + added
            aug_key = (cast, tuple(aug_T))
            if aug_key not in seen:
                seen.add(aug_key)
                visual_lines.append({"cast": cast, "tags": aug_T, "origin": "visual_backtranslation", "added": added})
                added_tag_counts.update(added)

    # Cap visual back-translation lines to balanced share (~1,200 lines) sorted by richness of added visual tags
    rng = random.Random(801)
    rng.shuffle(visual_lines)
    visual_lines = visual_lines[:1200]
    all_lines = base_lines + visual_lines

    out_path = os.path.join(DATA, "kept_store_r8.json")
    json.dump({
        "rounds": rounds,
        "n_base_kept": len(base_lines),
        "n_visual_augmented": len(visual_lines),
        "top_visual_tags": dict(added_tag_counts.most_common(40)),
        "lines": [{"cast": L["cast"], "tags": L["tags"]} for L in all_lines],
    }, open(out_path, "w", encoding="utf-8"), ensure_ascii=False)
    print(f"[D1.1] kept_store_r8.json: {len(base_lines)} direct kept + {len(visual_lines)} visual-grounded "
          f"= {len(all_lines)} total lines (top visual: {added_tag_counts.most_common(10)})", flush=True)
    return all_lines


def build_deficit_mined_bridge(kept_lines, usable, count, is_anomaly):
    """Targeted Deficit Mining + Counterfactual Slot-Swapped Bridge Synthesis -> DATA/danbooru_bridge_r8.json."""
    from treegen import Facets, rating, step_of
    r6_data = json.load(open(os.path.join(DATA, "lm_r6_argon", "corpus.json"), encoding="utf-8"))
    lib_counts = collections.Counter(
        t for L in r6_data["corpus"] if not L.get("extra") for t in set(L["tags"])
    )
    for L in kept_lines:
        lib_counts.update(set(L["tags"]) - CAST_TAGS)
    vocab = {t for t, c in lib_counts.items() if c >= 2}

    # Identify user's Keep Signature Tags (tags enriched in user's own lines + kept prompts)
    mine_counts = collections.Counter(
        t for L in r6_data["corpus"] if not L.get("pre") for t in set(L["tags"]) if t not in CAST_TAGS
    )
    for L in kept_lines:
        mine_counts.update(set(L["tags"]) - CAST_TAGS)
    keep_anchors = {t for t, c in mine_counts.most_common(600) if c >= 10}

    posts = [json.loads(l) for l in open(POOL, encoding="utf-8")]
    posts.sort(key=lambda p: -(p.get("score") or 0))

    candidates = []
    avail = collections.Counter()
    anchor_cooc = collections.Counter()

    for p in posts:
        G = [t.replace("_", " ") for t in p["general"]]
        S = set(G)
        if ("1girl" not in S or S & VIEWS or S & CROWD or S & MINORS
                or any(w in t for t in S for w in FURRY_WORDS)
                or any(is_anomaly(t) for t in S)):
            continue
        cast = "pair" if "1boy" in S else "solo"
        if cast == "solo" and "solo" not in S:
            continue
        tags = [t for t in G if usable(t)]
        body = [t for t in tags if t not in CAST_TAGS]
        if not body:
            continue
        known_ratio = sum(t in vocab for t in body) / len(body)
        n_anchors = sum(t in keep_anchors for t in body)
        new = [t for t in body if t not in vocab and count.get(t, 0) >= MIN_DANBOORU]
        if not new:
            continue
        # Standard high-density pass (known >= 0.85) OR Targeted Deficit Mining pass (known >= 0.72 with >= 4 Keep anchors)
        if known_ratio >= 0.85 or (known_ratio >= 0.72 and n_anchors >= 4 and len(new) <= 5):
            candidates.append((cast, p["character"], body, new, known_ratio, n_anchors))
            avail.update(set(new))
            if n_anchors >= 4:
                anchor_cooc.update(set(new))

    # A tag is viable if it has >= 15 contexts, OR >= 8 contexts with strong Keep anchor co-occurrence (deficit mined)
    viable = {
        t for t, c in avail.items()
        if c >= 15 or (c >= 8 and anchor_cooc[t] >= 6)
    }

    lines = []
    contexts = collections.Counter()
    for cast, chars, body, new, _, _ in candidates:
        vnew = [t for t in new if t in viable and contexts[t] < PER_TAG]
        if not vnew:
            continue
        taught = [t for t in new if t in viable]
        contexts.update(taught)
        names = [t.replace("_", " ") for t in chars]
        lead = ["1girl", "1boy", "hetero"] if cast == "pair" else ["1girl", "solo"]
        kept_body = [t for t in body if t not in lead and (t in vocab or t in viable)]
        lines.append({"cast": cast, "tags": lead + names[:1] + kept_body})

    # Counterfactual Slot-Swapped Bridge Synthesis: top up any deficit-mined tag with 8..14 contexts up to 15 contexts
    deficit_tags = [t for t in sorted(viable) if 0 < contexts[t] < 15]
    synth_count = 0
    if deficit_tags:
        fac = Facets(sorted(vocab | viable))
        refine_facets(fac)
        # Index user's kept templates by (rating, step, wear_substep)
        templates_by_slot = collections.defaultdict(list)
        rng = random.Random(802)
        own_lines = [L for L in r6_data["corpus"] if not L.get("pre")]
        rng.shuffle(own_lines)
        for L in own_lines[:4000]:
            rt = L["rating"]
            for idx, (t, st) in enumerate(zip(L["tags"], L["steps"])):
                if st >= 1:
                    sub = wear_substep(t) if st == 4 else (0, 0)
                    templates_by_slot[(rt, st, sub)].append((L["cast"], list(L["tags"]), idx, t))

        for dt in deficit_tags:
            f_dt = fac(dt)
            need = 15 - contexts[dt]
            for rt in ("sfw", "nsfw"):
                st = step_of(rt, f_dt)
                if st < 1:
                    continue
                sub = wear_substep(dt) if st == 4 else (0, 0)
                pool = templates_by_slot.get((rt, st, sub), []) or templates_by_slot.get((rt, st, (0, 0)), [])
                if not pool:
                    continue
                for cast, tpl_tags, idx, old_t in pool:
                    if need <= 0:
                        break
                    if dt in tpl_tags:
                        continue
                    swapped = tpl_tags[:idx] + [dt] + tpl_tags[idx + 1:]
                    lead = ["1girl", "1boy", "hetero"] if cast == "pair" else ["1girl", "solo"]
                    sc = scene.Scene.of(lead)
                    ok = True
                    for tok in swapped:
                        if not sc.fits(tok):
                            ok = False
                            break
                        sc.add(tok)
                    if ok:
                        lines.append({"cast": cast, "tags": lead + swapped})
                        contexts[dt] += 1
                        synth_count += 1
                        need -= 1

    out_path = os.path.join(DATA, "danbooru_bridge_r8.json")
    json.dump({
        "lines": lines,
        "new_tags": dict(contexts.most_common()),
        "n_synthesized": synth_count,
        "config": {"per_tag": PER_TAG, "min_contexts_effective": 15, "deficit_mined": True},
    }, open(out_path, "w", encoding="utf-8"), ensure_ascii=False)
    print(f"[D1.2] danbooru_bridge_r8.json: {len(lines)} bridge lines ({synth_count} slot-swapped), "
          f"{len(contexts)} new tags taught (min contexts={min(contexts.values(), default=0)}, "
          f"{sum(c >= 15 for c in contexts.values())} with >=15 contexts)", flush=True)
    return lines, contexts


def build_preference_pairs(rounds, out_name):
    """Extract contrastive (pos_tags, neg_tags) preference pairs from evaluation slots & character-matched batches."""
    from treegen import rating
    from v3.evalround import her
    con = connect()
    by_slot = collections.defaultdict(list)
    by_char = collections.defaultdict(lambda: {"keep": [], "trash": []})

    for pl, in con.execute(
        "SELECT payload FROM job WHERE kind = 'render' AND json_extract(payload, '$.round') IN (%s)"
        % ",".join("?" * len(rounds)),
        rounds,
    ):
        p = json.loads(pl)
        if p.get("dup_of"):
            continue
        v = where(os.path.join(p["folder"], p["name"] + ".png"))
        if not v:
            continue
        T = [t.replace("_", " ").strip() for t in tags_of(p["text"]) if t.strip()]
        cast = p.get("cast", "pair" if "1boy" in T else "solo")
        rt = rating(T)
        if "slot" in p:
            by_slot[(p["round"], p["slot"], cast)].append((v, rt, T))
        ch = her(T)
        if ch and v in ("keep", "trash"):
            by_char[(cast, rt, ch)][v].append(T)

    pairs = []
    seen = set()
    # 1. Exact same-seed slot pairs: Keep vs Trash (weight 2) and Keep vs Pass (weight 1)
    for (rnd, slot, cast), items in by_slot.items():
        keeps = [(rt, T) for v, rt, T in items if v == "keep"]
        negs = [(v, rt, T) for v, rt, T in items if v in ("trash", "pass")]
        for rt_k, tk in keeps:
            for v_n, rt_n, tn in negs:
                if rt_k != rt_n or tk == tn:
                    continue
                key = (cast, tuple(tk), tuple(tn))
                if key not in seen:
                    seen.add(key)
                    pairs.append({
                        "cast": cast,
                        "rating": rt_k,
                        "pos": [t for t in tk if t not in CAST_TAGS],
                        "neg": [t for t in tn if t not in CAST_TAGS],
                        "kind": f"slot_{v_n}",
                        "round": rnd,
                    })

    # 2. Same-character Keep vs Trash pairs across batches
    rng = random.Random(803)
    for (cast, rt, ch), bucket in by_char.items():
        if not bucket["keep"] or not bucket["trash"]:
            continue
        for tk in bucket["keep"][:10]:
            for tn in rng.sample(bucket["trash"], min(2, len(bucket["trash"]))):
                if tk == tn:
                    continue
                key = (cast, tuple(tk), tuple(tn))
                if key not in seen:
                    seen.add(key)
                    pairs.append({
                        "cast": cast,
                        "rating": rt,
                        "pos": [t for t in tk if t not in CAST_TAGS],
                        "neg": [t for t in tn if t not in CAST_TAGS],
                        "kind": "char_trash",
                    })

    out_path = os.path.join(DATA, out_name)
    json.dump({"rounds": rounds, "n_pairs": len(pairs), "pairs": pairs},
              open(out_path, "w", encoding="utf-8"), ensure_ascii=False)
    print(f"[D1.3] {out_name}: {len(pairs)} contrastive preference pairs from {rounds}", flush=True)
    return pairs


def build_all(_args=None):
    usable, count, is_anomaly = make_usable_fn()
    kept_lines = build_keeps_and_visual_backtranslation(usable, count)
    build_deficit_mined_bridge(kept_lines, usable, count, is_anomaly)
    build_preference_pairs(["r1", "r2", "r3", "r4", "r5", "20261017"], "preference_pairs_r6.json")
    build_preference_pairs(["r1", "r2", "r3", "r4", "r5", "20261017", "r6_argon", "r7"], "preference_pairs_r8.json")


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["build"], default="build", nargs="?")
    a = ap.parse_args()
    build_all(a)
