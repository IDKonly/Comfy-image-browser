"""Fold the LoRA into the weights so the result loads as a plain TIPO model.

kgen loads a model by name or directory, not by adapter, so a merged copy is what the
extension can actually consume.
"""
import argparse, torch, os
from transformers import AutoModelForCausalLM, AutoTokenizer
from peft import PeftModel

ap = argparse.ArgumentParser()
ap.add_argument("--base", default="KBlueLeaf/TIPO-500M")
ap.add_argument("--adapter", default="tipo-lora/adapter")
ap.add_argument("--out", default="TIPO-500M-personal")
a = ap.parse_args()

model = AutoModelForCausalLM.from_pretrained(a.base, dtype=torch.float16)
model = PeftModel.from_pretrained(model, a.adapter).merge_and_unload()
model.save_pretrained(a.out, safe_serialization=True)
AutoTokenizer.from_pretrained(a.base).save_pretrained(a.out)
print("merged ->", os.path.abspath(a.out))
print(sorted(os.listdir(a.out)))
