"""LoRA fine-tune of TIPO on the tag sets this user actually chose and kept.

TIPO is a LLaMA-architecture causal LM, so the whole job is: feed it records in its own
format and let it predict them. Training on several tag orderings per image is what
teaches expansion -- every prefix of a shuffled tag line is a plausible user input, and
the rest of the line is the answer we want back.
"""
import json, argparse, os, math
import torch
from torch.utils.data import Dataset
from transformers import (AutoModelForCausalLM, AutoTokenizer, Trainer,
                          TrainingArguments, DataCollatorForLanguageModeling)
from peft import LoraConfig, get_peft_model


class Records(Dataset):
    def __init__(self, path, tok, max_len):
        self.rows = []
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                text = json.loads(line)["text"] + tok.eos_token
                ids = tok(text, truncation=True, max_length=max_len)["input_ids"]
                self.rows.append(ids)

    def __len__(self):
        return len(self.rows)

    def __getitem__(self, i):
        return {"input_ids": self.rows[i]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", default="KBlueLeaf/TIPO-500M")
    ap.add_argument("--train", default="train.jsonl")
    ap.add_argument("--val", default="val.jsonl")
    ap.add_argument("--out", default="tipo-lora")
    ap.add_argument("--epochs", type=float, default=2.0)
    ap.add_argument("--lr", type=float, default=1e-4)
    ap.add_argument("--rank", type=int, default=16)
    ap.add_argument("--batch", type=int, default=16)
    ap.add_argument("--accum", type=int, default=2)
    ap.add_argument("--max-len", type=int, default=384)
    args = ap.parse_args()

    tok = AutoTokenizer.from_pretrained(args.model)
    # Padding must not be the EOS token: the collator masks pad ids out of the labels,
    # which would also mask every real EOS and leave the model unable to stop.
    if tok.pad_token is None or tok.pad_token == tok.eos_token:
        tok.pad_token = tok.unk_token or tok.bos_token
    model = AutoModelForCausalLM.from_pretrained(args.model, torch_dtype=torch.bfloat16)
    model.config.use_cache = False
    model.config.pad_token_id = tok.pad_token_id

    model = get_peft_model(model, LoraConfig(
        r=args.rank, lora_alpha=args.rank * 2, lora_dropout=0.05, bias="none",
        task_type="CAUSAL_LM",
        target_modules=["q_proj", "k_proj", "v_proj", "o_proj",
                        "gate_proj", "up_proj", "down_proj"]))
    model.print_trainable_parameters()

    train_ds, val_ds = Records(args.train, tok, args.max_len), Records(args.val, tok, args.max_len)
    print(f"train records {len(train_ds)}  val records {len(val_ds)}")

    trainer = Trainer(
        model=model,
        args=TrainingArguments(
            output_dir=args.out,
            num_train_epochs=args.epochs,
            per_device_train_batch_size=args.batch,
            per_device_eval_batch_size=args.batch,
            gradient_accumulation_steps=args.accum,
            learning_rate=args.lr,
            lr_scheduler_type="cosine",
            warmup_ratio=0.03,
            bf16=True,
            logging_steps=25,
            eval_strategy="steps",
            eval_steps=200,
            save_strategy="steps",
            save_steps=400,
            save_total_limit=2,
            report_to=[],
        ),
        train_dataset=train_ds,
        eval_dataset=val_ds,
        data_collator=DataCollatorForLanguageModeling(tok, mlm=False),
    )
    trainer.train()
    model.save_pretrained(os.path.join(args.out, "adapter"))
    tok.save_pretrained(os.path.join(args.out, "adapter"))

    metrics = trainer.evaluate()
    metrics["perplexity"] = math.exp(metrics["eval_loss"])
    print(json.dumps(metrics, indent=2))
    with open(os.path.join(args.out, "metrics.json"), "w") as fh:
        json.dump(metrics, fh, indent=2)


if __name__ == "__main__":
    main()
