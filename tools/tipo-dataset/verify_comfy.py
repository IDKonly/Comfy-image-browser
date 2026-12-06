"""End-to-end check inside ComfyUI's own python: load the local model through kgen and
run the same call path the TIPO node uses."""
import sys, io
from pathlib import Path
import kgen.models as models
from kgen.executor.tipo import parse_tipo_request, tipo_runner
from kgen.formatter import seperate_tags, apply_format
from kgen.metainfo import TIPO_DEFAULT_FORMAT

COMFY = Path(r"E:/ComfyUI_windows_portable_nvidia/ComfyUI")
models.model_dir = COMFY / "models" / "kgen"
target = str(models.model_dir / "TIPO-500M-personal")

# The same listing the patched extension builds.
listed = sorted(str(p) for p in models.model_dir.iterdir()
                if p.is_dir() and (p / "config.json").exists())
print("dropdown would list:", listed)
assert target in listed, "local model not visible to the extension"

models.load_model(target, False, device="cuda")
print("loaded:", models.current_model_name)

tag_map = seperate_tags([t.strip() for t in "1girl, blue archive".split(",")])
meta, operations, general, nl = parse_tipo_request(
    tag_map, "", tag_length_target="long", generate_extra_nl_prompt=False)
result, timing = tipo_runner(meta, operations, general, nl, seed=1)
out = apply_format(result, TIPO_DEFAULT_FORMAT["tag only (DTG mode)"])
print("\n--- generated ---")
print(out)
print("\ntiming:", {k: round(v, 2) for k, v in timing.items() if isinstance(v, (int, float))})
