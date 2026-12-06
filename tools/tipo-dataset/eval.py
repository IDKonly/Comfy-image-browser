"""Does the fine-tune actually generate this user's prompts?

Both models get the same seeds and the same sampling. For each completion we ask how
typical its tags are of the corpus the user curated -- the share of generated tags that
appear in that corpus at all, and the median frequency of the ones that do. A model
that has moved toward the user's taste scores higher on both.
"""
import json, argparse, collections, statistics, torch
from transformers import AutoModelForCausalLM, AutoTokenizer
from peft import PeftModel
from normalize import tags_of

SEEDS = [
    "1girl, blue archive",
    "1girl, hololive",
    "1girl, school uniform",
    "2girls, swimsuit",
    "1girl, solo, long hair",
]


def generate(model, tok, text, n, seed):
    torch.manual_seed(seed)
    ids = tok(text, return_tensors="pt").to(model.device)
    out = model.generate(**ids, do_sample=True, temperature=0.8, top_p=0.95,
                         max_new_tokens=256, num_return_sequences=n,
                         pad_token_id=tok.pad_token_id, eos_token_id=tok.eos_token_id)
    res = []
    for row in out:
        full = tok.decode(row, skip_special_tokens=True)
        body = full.split("tag:", 1)[-1]
        res.append([t for t in tags_of(body) if t])
    return res


def score(runs, df, total, seed_tags):
    known, freqs, novel = [], [], collections.Counter()
    for tags in runs:
        tags = [t for t in tags if t not in seed_tags]
        if not tags:
            continue
        hit = [t for t in tags if t in df]
        known.append(len(hit) / len(tags))
        freqs.extend(df[t] / total for t in hit)
        for t in tags:
            novel[t] += 1
    return {
        "in_corpus_share": round(statistics.mean(known), 3) if known else 0.0,
        "median_tag_frequency": round(statistics.median(freqs), 4) if freqs else 0.0,
        "distinct_tags": len(novel),
        "top_tags": [t for t, _ in novel.most_common(12)],
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", default="KBlueLeaf/TIPO-500M")
    ap.add_argument("--adapter", default="tipo-lora/adapter")
    ap.add_argument("--n", type=int, default=8)
    args = ap.parse_args()

    df = json.load(open("tag_df.json", encoding="utf-8"))
    total = 19480
    tok = AutoTokenizer.from_pretrained(args.base)
    if tok.pad_token is None or tok.pad_token == tok.eos_token:
        tok.pad_token = tok.unk_token
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    base = AutoModelForCausalLM.from_pretrained(args.base, dtype=torch.bfloat16).to(dev).eval()

    result = {}
    for label, model in (("base", base), ("tuned", None)):
        if model is None:
            model = PeftModel.from_pretrained(base, args.adapter).eval()
        runs, seeds_used = [], set()
        for i, s in enumerate(SEEDS):
            seeds_used |= set(tags_of(s))
            runs += generate(model, tok, f"target: <|long|>\ntag: {s}", args.n, 100 + i)
        result[label] = score(runs, df, total, seeds_used)
        result[label]["mean_tags_out"] = round(statistics.mean(len(r) for r in runs), 1)
    json.dump(result, open("eval.json", "w", encoding="utf-8"), indent=2, ensure_ascii=False)
    print(json.dumps(result, indent=2, ensure_ascii=False).encode("ascii", "replace").decode())


if __name__ == "__main__":
    main()
