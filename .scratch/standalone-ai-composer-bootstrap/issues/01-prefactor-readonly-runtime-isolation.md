# 01: Prefactor read-only install isolation, executable-anchored paths, and pure-NumPy ML worker runtime

**What to build:** Make the `AI Composer` service, ML worker bridge, and resident Python ML worker execute cleanly from a read-only installation directory (such as `C:\Program Files`) and from any arbitrary working directory (`CWD`), using an isolated pure-NumPy runtime footprint without `scikit-learn` or `scipy`, routing every mutable cache and checkpoint write strictly to `%APPDATA%`, self-resolving the running `comfyview-gpui.exe` binary for `--lexicon` subcommands, and falling back transparently from failed CUDA initialization to CPU on outdated NVIDIA drivers.

**Blocked by:** None (can start immediately)

**Status:** ready-for-agent

- [ ] Launching ComfyView and invoking the resident ML worker when the current working directory (`CWD`) is an unrelated directory outside the application root resolves all bundled worker scripts, tag dictionaries, and knowledge-base seeds relative to the running executable (`current_exe`) and `%APPDATA%` without path-not-found errors.
- [ ] Spawning the Python ML worker enforces site and bytecode isolation (`PYTHONNOUSERSITE=1`, `-B` / `PYTHONDONTWRITEBYTECODE=1`, `-X utf8`, and sanitized `PYTHONPATH` restricted to ComfyView script roots) so host-wide Python environment variables, roaming user site-packages, and read-only installation folders never cause import failures or `.pyc` write attempts.
- [ ] Running `Produce`, tag-component `--lexicon` classification, and Failure/Preference Critic evaluation against a read-only installation directory performs zero write attempts inside the installation tree—reading bundled caches and checkpoints strictly as immutable seeds while writing any newly classified lexicon entries, producer state, SQLite ledgers, and user-trained `kb` checkpoints exclusively under `%APPDATA%`.
- [ ] The `--lexicon` subprocess resolver automatically finds `comfyview-gpui.exe` in packaged application root layouts (via executable path injection from the Rust ML bridge as well as beside-executable lookup) without requiring a Cargo `target/` build directory.
- [ ] Binary ROC-AUC computation and all `AI Composer` inference and retraining code paths execute using pure NumPy + PyTorch with zero `scikit-learn` or `scipy` imports required at runtime.
- [ ] In `device="auto"` mode, if `torch.cuda.is_available()` is false or CUDA device/tensor initialization fails at runtime (such as on a PC with an outdated NVIDIA driver), the resident ML worker catches the error, clears partial CUDA state, and completes the request on `"cpu"`, reporting the fallback device provenance in worker status.
- [ ] Automated opaque-box `FA7` E2E and Python unit tests verify read-only script/install directory immutability, arbitrary-`CWD` startup, zero `scikit-learn`/`scipy` execution, and simulated CUDA-initialization-failure fallback to CPU.
