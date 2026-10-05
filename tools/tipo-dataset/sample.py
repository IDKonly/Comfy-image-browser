"""Generate with the base model and the fine-tune side by side.

Same seed prompt, same sampling settings, so any difference in the tags that come back
is the fine-tune's doing. The prompt is built the way kgen builds it, because that is
what the extension will send.
"""
import argparse, json, torch
from transformers import AutoModelForCausalLM, AutoTokenizer
from peft import PeftModel


def prompt_for(seed_tags, length="long", characters=None, copyrights=None):
    head = []
    if characters:
        head.append(f"characters: {characters}")
    if copyrights:
        head.append(f"copyrights: {copyrights}")
    head.append(f"target: <|{length}|>")
    head.append(f"tag: {seed_tags}")
    return "\n".join(head)


def run(model, tok, text, n, temperature, top_p, seed):
    torch.manual_seed(seed)
    ids = tok(text, return_tensors="pt").to(model.device)
    out = model.generate(**ids, do_sample=True, temperature=temperature, top_p=top_p,
                         max_new_tokens=256, num_return_sequences=n,
                         pad_token_id=tok.pad_token_id, eos_token_id=tok.eos_token_id)
    res = []
    for row in out:
        full = tok.decode(row, skip_special_tokens=True)
        res.append(full[len(text):].strip() if full.startswith(text) else full)
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", default="KBlueLeaf/TIPO-500M")
    ap.add_argument("--adapter", default="tipo-lora/adapter")
    ap.add_argument("--seed-tags", default="1girl, blue archive")
    ap.add_argument("--length", default="long")
    ap.add_argument("--n", type=int, default=3)
    ap.add_argument("--temperature", type=float, default=0.7)
    ap.add_argument("--top-p", type=float, default=0.95)
    ap.add_argument("--seed", type=int, default=0)
    ap.add_argument("--out", default="samples.txt")
    args = ap.parse_args()

    tok = AutoTokenizer.from_pretrained(args.base)
    if tok.pad_token is None or tok.pad_token == tok.eos_token:
        tok.pad_token = tok.unk_token or tok.bos_token
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    base = AutoModelForCausalLM.from_pretrained(args.base, dtype=torch.bfloat16).to(dev).eval()
    text = prompt_for(args.seed_tags, args.length)

    lines = [f"PROMPT\n{text}\n"]
    lines.append("=" * 70 + "\nBASE " + args.base + "\n" + "=" * 70)
    lines += [f"[{i}] {s}" for i, s in enumerate(
        run(base, tok, text, args.n, args.temperature, args.top_p, args.seed))]

    tuned = PeftModel.from_pretrained(base, args.adapter).eval()
    lines.append("\n" + "=" * 70 + "\nFINE-TUNED\n" + "=" * 70)
    lines += [f"[{i}] {s}" for i, s in enumerate(
        run(tuned, tok, text, args.n, args.temperature, args.top_p, args.seed))]

    out = "\n".join(lines)
    open(args.out, "w", encoding="utf-8").write(out)
    print(out.encode("ascii", "replace").decode())


if __name__ == "__main__":
    main()
