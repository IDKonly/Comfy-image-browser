"""Put the fine-tuned model where z-tipo-extension can load it.

The extension builds its model dropdown from kgen's hard-coded list, which only knows
about the published TIPO releases. It already has a non-GGUF branch that hands whatever
string it was given straight to `LlamaForCausalLM.from_pretrained`, so a local directory
works as-is -- it just never appears in the list. This copies the model into ComfyUI's
kgen model dir and adds one block to the extension that lists local directories too.

Re-runnable: the patch is skipped when already present, so run it again after updating
the extension.
"""
import argparse, shutil, os, sys

MARKER = "# --- local TIPO models (comfyview tipo-dataset) ---"
ANCHOR = "] + [i[0] for i in models.tipo_model_list]"
BLOCK = f"""
{MARKER}
# Directories under the kgen model dir that hold a transformers model. The extension's
# non-GGUF branch passes the entry straight to from_pretrained, so a full path is what
# it needs. Appended last so the stock default is unchanged.
MODEL_NAME_LIST = MODEL_NAME_LIST + sorted(
    str(p) for p in models.model_dir.iterdir()
    if p.is_dir() and (p / "config.json").exists()
)
# --- end local TIPO models ---
"""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--comfy", default=r"E:/ComfyUI_windows_portable_nvidia/ComfyUI")
    ap.add_argument("--model", default="TIPO-500M-personal")
    args = ap.parse_args()

    src = os.path.abspath(args.model)
    dst = os.path.join(args.comfy, "models", "kgen", os.path.basename(src))
    ext = os.path.join(args.comfy, "custom_nodes", "z-tipo-extension", "nodes", "tipo.py")
    if not os.path.isdir(src):
        sys.exit(f"model not found: {src}")
    if not os.path.isfile(ext):
        sys.exit(f"z-tipo-extension not found: {ext}")

    os.makedirs(os.path.dirname(dst), exist_ok=True)
    if os.path.abspath(dst) != src:
        if os.path.isdir(dst):
            shutil.rmtree(dst)
        shutil.copytree(src, dst)
    print("model  ->", dst)

    code = open(ext, encoding="utf-8").read()
    if MARKER in code:
        print("patch  -> already applied")
    else:
        if ANCHOR not in code:
            sys.exit("could not find the model-list block in tipo.py; patch by hand")
        shutil.copy2(ext, ext + ".bak")
        code = code.replace(ANCHOR, ANCHOR + "\n" + BLOCK, 1)
        open(ext, "w", encoding="utf-8").write(code)
        print("patch  ->", ext, "(backup at tipo.py.bak)")
    print("\nRestart ComfyUI, then pick this entry in the TIPO node's model list:")
    print("   ", dst)


if __name__ == "__main__":
    main()
