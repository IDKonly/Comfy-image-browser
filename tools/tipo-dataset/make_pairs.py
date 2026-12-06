"""dataset.jsonl -> the exact text records TIPO reads.

The format is not ours to invent: kgen builds a model prompt as a block of `key: value`
meta lines, a `target: <|length|>` line, and a `tag:` line it then continues. Training
records have to be byte-identical in shape or the fine-tune teaches a format the
extension never produces. Quality, meta and rating are left out on purpose -- the
boilerplate was stripped from the corpus, so writing empty fields would only teach the
model to emit them.
"""
import json, random, argparse, collections, os

# kgen.metainfo.TARGET_TIPO, inlined so the bucket edges are visible here.
BUCKETS = (("very_short", 18), ("short", 36), ("long", 54), ("very_long", 10**9))


def length_token(n):
    for name, upper in BUCKETS:
        if n < upper:
            return name
    return "very_long"


def record(row, rng, shuffle=True):
    special = row.get("special", [])
    general = list(row.get("general", []))
    if shuffle:
        rng.shuffle(general)
    tags = special + general
    if not tags:
        return None
    head = []
    for key in ("artist", "characters", "copyrights"):
        if row.get(key):
            head.append(f"{key}: {', '.join(row[key])}")
    head.append(f"target: <|{length_token(len(tags))}|>")
    head.append(f"tag: {', '.join(tags)}")
    return "\n".join(head)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", default="dataset.jsonl")
    ap.add_argument("--out", default="train.jsonl")
    ap.add_argument("--val", default="val.jsonl")
    ap.add_argument("--orders", type=int, default=4,
                    help="tag orderings per image; any prefix must be a valid input")
    ap.add_argument("--val-frac", type=float, default=0.03)
    ap.add_argument("--pools", default="screened,preferred",
                    help="_trash is excluded: it is a negative, not a target")
    args = ap.parse_args()

    pools = set(args.pools.split(","))
    rng = random.Random(0)
    rows = []
    counts = collections.Counter()
    with open(args.src, encoding="utf-8") as fh:
        for line in fh:
            row = json.loads(line)
            counts[row["pool"]] += 1
            if row["pool"] in pools:
                rows.append(row)
    rng.shuffle(rows)

    cut = int(len(rows) * args.val_frac)
    val, train = rows[:cut], rows[cut:]
    written = collections.Counter()
    for name, subset, orders in ((args.out, train, args.orders), (args.val, val, 1)):
        with open(name, "w", encoding="utf-8") as fh:
            for row in subset:
                for k in range(orders):
                    text = record(row, rng, shuffle=k > 0)
                    if text:
                        fh.write(json.dumps({"text": text}, ensure_ascii=False) + "\n")
                        written[name] += 1
    lens = sorted(len(r.get("special", [])) + len(r.get("general", [])) for r in rows)
    print(json.dumps({
        "pools_in_source": dict(counts),
        "images_used": len(rows), "train_images": len(train), "val_images": len(val),
        "records_written": dict(written),
        "tags_per_image": {"median": lens[len(lens) // 2], "p10": lens[len(lens) // 10],
                           "p90": lens[len(lens) * 9 // 10]},
        "example": record(rows[0], rng, shuffle=False),
    }, indent=2, ensure_ascii=False).encode("ascii", "replace").decode())


if __name__ == "__main__":
    main()
