"""Deterministic repository guardrails for ComfyView (100% Python 3.12 stdlib).

Checks:
1. Active Markdown links resolve on disk and (in Git repos) point to tracked repo paths.
2. Zero #[ignore], todo!(), or unimplemented!() stubs in active Rust crates.
3. Zero tokio::net::TcpListener::bind() (qualified or imported) across apps/, crates/, and nas-feed/ (including tests).
4. Zero synchronous ShellViewAction::OpenOverlay / OpenBatchCropFromSingle dispatches inside GPUI entity leases (cx.listener, non-test .update, or non-test self.sink/this.sink without an inner .defer).
5. Valid Python AST syntax and zero SyntaxWarnings across tools/v3/, tests/e2e/, and scripts/.
6. Zero unarchived src-tauri / Tauri CLI references in active entrypoints and CI workflows.
"""

from __future__ import annotations

import ast
import os
import re
import subprocess
import sys
import warnings
from pathlib import Path
from urllib.parse import unquote

REPO_ROOT = Path(__file__).resolve().parent.parent

LINK_RE = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
INLINE_CODE_RE = re.compile(r"`[^`]*`")
RUST_STUB_RE = re.compile(r"#\s*\[\s*ignore\b|\btodo!\s*\(|\bunimplemented!\s*\(")
TOKIO_BIND_RE = re.compile(r"\btokio::net::TcpListener::bind\s*\(")
TOKIO_USE_STMT_RE = re.compile(r"\buse\s+(?:::)?tokio::([^;]+);")
GPUI_LEASE_ACTION_RE = re.compile(
    r"\bShellViewAction::(?:OpenOverlay|OpenBatchCropFromSingle)\b"
)
GPUI_CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
GPUI_INNER_CFG_TEST_RE = re.compile(r"#\s*!\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
GPUI_SCOPE_CALL_RE = re.compile(
    r"(?P<self_sink>(?:\(\s*)?\b(?:self|this)\s*\.\s*sink(?:\s*\))?(?:\s*\.\s*dispatch)?\s*\()|"
    r"(?P<listener>\bcx\s*\.\s*listener\s*\()|"
    r"(?P<update>\.\s*update\s*\()|"
    r"(?P<defer>\.\s*defer\s*\()"
)


def _collect_tokio_net_brace_items(
    brace_body: str,
    listener_aliases: set[str],
    module_aliases: set[str],
) -> None:
    for item in brace_body.split(","):
        tok = " ".join(item.split())
        if not tok:
            continue
        if tok in ("*", "TcpListener"):
            listener_aliases.add("TcpListener")
        elif m := re.fullmatch(r"TcpListener\s+as\s+([A-Za-z_]\w*)", tok):
            if m.group(1) != "_":
                listener_aliases.add(m.group(1))
        elif tok == "self":
            module_aliases.add("net")
        elif m := re.fullmatch(r"self\s+as\s+([A-Za-z_]\w*)", tok):
            if m.group(1) != "_":
                module_aliases.add(m.group(1))


def _extract_tokio_net_aliases(stripped_source: str) -> tuple[set[str], set[str]]:
    """Return `(listener_aliases, module_aliases)` imported from `tokio::net`."""
    listener_aliases: set[str] = set()
    module_aliases: set[str] = set()

    for match in TOKIO_USE_STMT_RE.finditer(stripped_source):
        body = " ".join(match.group(1).split())
        if body in ("*", "net"):
            module_aliases.add("net")
            continue
        if m := re.fullmatch(r"net\s+as\s+([A-Za-z_]\w*)", body):
            if m.group(1) != "_":
                module_aliases.add(m.group(1))
            continue
        if body.startswith("net::"):
            rest = body[len("net::") :].strip()
            if rest.startswith("{") and rest.endswith("}"):
                _collect_tokio_net_brace_items(rest[1:-1], listener_aliases, module_aliases)
            else:
                _collect_tokio_net_brace_items(rest, listener_aliases, module_aliases)
            continue
        if body.startswith("{") and body.endswith("}"):
            inner = body[1:-1]
            for m in re.finditer(r"\bnet::\{([^}]*)\}", inner):
                _collect_tokio_net_brace_items(m.group(1), listener_aliases, module_aliases)
            inner_no_nested = re.sub(r"\bnet::\{[^}]*\}", "", inner)
            for item in inner_no_nested.split(","):
                tok = " ".join(item.split())
                if not tok:
                    continue
                if tok == "net":
                    module_aliases.add("net")
                elif m := re.fullmatch(r"net\s+as\s+([A-Za-z_]\w*)", tok):
                    if m.group(1) != "_":
                        module_aliases.add(m.group(1))
                elif tok.startswith("net::"):
                    _collect_tokio_net_brace_items(
                        tok[len("net::") :].strip(), listener_aliases, module_aliases
                    )

    return listener_aliases, module_aliases


def _strip_rust_comments_and_strings(line: str) -> str:
    """Remove // line comments and double-quoted string literals from a single Rust line."""
    out: list[str] = []
    i = 0
    n = len(line)
    in_str = False
    while i < n:
        ch = line[i]
        if in_str:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            break
        if ch == '"':
            in_str = True
            i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _strip_rust_source_preserve_lines(source: str) -> list[str]:
    """Strip Rust comments, string literals, raw strings, and char literals while preserving line count."""
    out: list[str] = []
    i = 0
    n = len(source)
    block_depth = 0
    while i < n:
        ch = source[i]
        if block_depth > 0:
            if ch == "/" and i + 1 < n and source[i + 1] == "*":
                block_depth += 1
                i += 2
                continue
            if ch == "*" and i + 1 < n and source[i + 1] == "/":
                block_depth -= 1
                i += 2
                continue
            if ch == "\n":
                out.append("\n")
            i += 1
            continue

        # Line comment
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            i += 2
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Block comment
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            block_depth = 1
            i += 2
            continue

        # Raw string literal: r"...", r#"..."#, br#"..."#
        if ch in ("r", "b"):
            raw_start = i
            if ch == "b" and i + 1 < n and source[i + 1] == "r":
                j = i + 2
            elif ch == "r":
                j = i + 1
            else:
                j = -1
            if j != -1 and (raw_start == 0 or not (source[raw_start - 1].isalnum() or source[raw_start - 1] == "_")):
                hashes = 0
                while j < n and source[j] == "#":
                    hashes += 1
                    j += 1
                if j < n and source[j] == '"':
                    j += 1
                    closing = '"' + ("#" * hashes)
                    while j < n:
                        if source.startswith(closing, j):
                            j += len(closing)
                            break
                        if source[j] == "\n":
                            out.append("\n")
                        j += 1
                    out.append(" ")
                    i = j
                    continue

        # Double-quoted string literal
        if ch == '"':
            i += 1
            while i < n:
                c = source[i]
                if c == "\\" and i + 1 < n:
                    if source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if c == "\n":
                    out.append("\n")
                if c == '"':
                    i += 1
                    break
                i += 1
            out.append(" ")
            continue

        # Char literal (distinguished from lifetime like 'a / 'static)
        if ch == "'":
            if i + 2 < n and source[i + 1] != "\\" and source[i + 1] != "'" and source[i + 1] != "\n" and source[i + 2] == "'":
                out.append(" ")
                i += 3
                continue
            if i + 2 < n and source[i + 1] == "\\":
                j = i + 2
                while j < n and source[j] != "'" and source[j] != "\n" and (j - i) <= 12:
                    j += 1
                if j < n and source[j] == "'":
                    out.append(" ")
                    i = j + 1
                    continue

        out.append(ch)
        i += 1

    return "".join(out).splitlines()


def _active_markdown_files(repo_root: Path | None = None) -> list[Path]:
    base_root = repo_root if repo_root is not None else REPO_ROOT
    files: list[Path] = []
    for rel in (
        "README.md",
        "AGENTS.md",
        "GEMINI.md",
        "CODING_STANDARDS.md",
        "GLOSSARY.md",
        "progress.md",
        "nas-feed/README.md",
    ):
        p = base_root / rel
        if p.is_file():
            files.append(p)
    docs_dir = base_root / "docs"
    if docs_dir.is_dir():
        files.extend(sorted(docs_dir.glob("*.md")))
        adr_dir = docs_dir / "adr"
        if adr_dir.is_dir():
            files.extend(sorted(adr_dir.glob("*.md")))
        agents_dir = docs_dir / "agents"
        if agents_dir.is_dir():
            files.extend(sorted(agents_dir.glob("*.md")))
    return files


def _git_tracked_entries(base_root: Path) -> tuple[set[str], set[str]] | None:
    """Return `(tracked_files, tracked_dirs)` normalized as lowercase POSIX paths, or None outside Git."""
    if not (base_root / ".git").exists():
        return None
    try:
        proc = subprocess.run(
            ["git", "-C", str(base_root), "ls-files", "-z"],
            capture_output=True,
            check=False,
        )
    except OSError:
        return None
    if proc.returncode != 0:
        return None

    tracked_files: set[str] = set()
    tracked_dirs: set[str] = set()
    for raw in proc.stdout.split(b"\x00"):
        if not raw:
            continue
        rel = raw.decode("utf-8", errors="replace").replace("\\", "/").strip("/")
        if not rel:
            continue
        rel_lower = rel.lower()
        tracked_files.add(rel_lower)
        parts = rel_lower.split("/")
        for idx in range(1, len(parts)):
            tracked_dirs.add("/".join(parts[:idx]))
    return tracked_files, tracked_dirs


def check_markdown_links(repo_root: Path | None = None) -> list[str]:
    base_root = (repo_root if repo_root is not None else REPO_ROOT).resolve()
    errors: list[str] = []
    repo_posix_lower = base_root.as_posix().lower()
    file_prefix = f"file:///{repo_posix_lower}/"
    git_tracked = _git_tracked_entries(base_root)

    def _check_tracked(rel_md: str, lineno: int, target: str, resolved: Path) -> None:
        if git_tracked is None:
            return
        try:
            rel_target = resolved.relative_to(base_root).as_posix().strip("/")
        except ValueError:
            return
        if not rel_target or rel_target == ".":
            return
        tracked_files, tracked_dirs = git_tracked
        key = rel_target.lower()
        is_tracked = key in tracked_dirs if resolved.is_dir() else key in tracked_files
        if not is_tracked:
            errors.append(
                f"[links] {rel_md}:{lineno} links to untracked/gitignored repo path -> {target}"
            )

    for md_path in _active_markdown_files(base_root):
        rel_md = md_path.relative_to(base_root).as_posix()
        in_fence = False
        for lineno, raw_line in enumerate(
            md_path.read_text(encoding="utf-8", errors="replace").splitlines(), 1
        ):
            stripped = raw_line.lstrip()
            if stripped.startswith("```"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            cleaned = INLINE_CODE_RE.sub("", raw_line)
            for match in LINK_RE.finditer(cleaned):
                target = match.group(1).strip()
                if not target or target.startswith(
                    ("http://", "https://", "mailto:", "conversation://", "#")
                ):
                    continue
                target_no_frag = target.split("#", 1)[0].strip()
                if not target_no_frag:
                    continue
                unquoted = unquote(target_no_frag)
                lower = unquoted.lower()
                if lower.startswith("file:///"):
                    if lower.startswith(file_prefix):
                        sub_rel = unquoted[len(file_prefix) :]
                        resolved = (base_root / sub_rel).resolve()
                        if not resolved.exists():
                            errors.append(
                                f"[links] {rel_md}:{lineno} broken workspace link -> {target}"
                            )
                        else:
                            _check_tracked(rel_md, lineno, target, resolved)
                    # Ignore external file:/// paths outside this repo (e.g. ~/.gemini artifacts)
                    continue
                resolved = (md_path.parent / unquoted).resolve()
                if not resolved.exists():
                    errors.append(
                        f"[links] {rel_md}:{lineno} broken relative link -> {target}"
                    )
                else:
                    _check_tracked(rel_md, lineno, target, resolved)
    return errors


def check_rust_stubs_and_sockets(repo_root: Path | None = None) -> list[str]:
    base_root = repo_root if repo_root is not None else REPO_ROOT
    errors: list[str] = []
    rust_roots = [base_root / "apps", base_root / "crates", base_root / "nas-feed"]

    for root in rust_roots:
        if not root.is_dir():
            continue
        for rs_path in sorted(root.rglob("*.rs")):
            rel_rs = rs_path.relative_to(base_root).as_posix()
            in_block_comment = False
            stripped_lines: list[tuple[int, str, str]] = []

            for lineno, raw_line in enumerate(
                rs_path.read_text(encoding="utf-8", errors="replace").splitlines(), 1
            ):
                line = raw_line
                if in_block_comment:
                    end_idx = line.find("*/")
                    if end_idx == -1:
                        continue
                    line = line[end_idx + 2 :]
                    in_block_comment = False
                while "/*" in line:
                    start_idx = line.find("/*")
                    end_idx = line.find("*/", start_idx + 2)
                    if end_idx == -1:
                        line = line[:start_idx]
                        in_block_comment = True
                        break
                    line = line[:start_idx] + line[end_idx + 2 :]

                code = _strip_rust_comments_and_strings(line)
                stripped_lines.append((lineno, raw_line, code))

            stripped_source = "\n".join(code for _, _, code in stripped_lines)
            listener_aliases, module_aliases = _extract_tokio_net_aliases(stripped_source)
            bind_patterns: list[re.Pattern[str]] = [TOKIO_BIND_RE]
            if listener_aliases:
                joined_listeners = "|".join(re.escape(name) for name in sorted(listener_aliases))
                bind_patterns.append(re.compile(rf"(?<!::)\b(?:{joined_listeners})::bind\s*\("))
            if module_aliases:
                joined_modules = "|".join(re.escape(name) for name in sorted(module_aliases))
                bind_patterns.append(
                    re.compile(rf"(?<!::)\b(?:{joined_modules})::TcpListener::bind\s*\(")
                )

            for lineno, raw_line, code in stripped_lines:
                if RUST_STUB_RE.search(code):
                    errors.append(
                        f"[rust-stub] {rel_rs}:{lineno} contains forbidden stub/ignore -> {raw_line.strip()}"
                    )

                if any(pat.search(code) for pat in bind_patterns):
                    errors.append(
                        f"[socket] {rel_rs}:{lineno} uses tokio::net::TcpListener::bind; "
                        "use std::net::TcpListener::bind + set_nonblocking(true) + from_std"
                    )
    return errors


def check_gpui_lease_hazards(repo_root: Path | None = None) -> list[str]:
    """Flag synchronous OpenOverlay / OpenBatchCropFromSingle dispatches inside GPUI entity leases."""
    base_root = repo_root if repo_root is not None else REPO_ROOT
    gpui_src = base_root / "apps" / "comfyview-gpui" / "src"
    if not gpui_src.is_dir():
        return []

    errors: list[str] = []
    for rs_path in sorted(gpui_src.rglob("*.rs")):
        rel_rs = rs_path.relative_to(base_root).as_posix()
        raw_source = rs_path.read_text(encoding="utf-8", errors="replace")
        raw_lines = raw_source.splitlines()
        code_lines = _strip_rust_source_preserve_lines(raw_source)

        paren_depth = 0
        brace_depth = 0
        # Stack of (scope_kind, open_paren_depth) for listener / update / defer calls.
        call_scopes: list[tuple[str, int]] = []
        # Brace depths where #[cfg(test)] items opened.
        cfg_test_braces: list[int] = []
        pending_cfg_test = False
        file_is_cfg_test = False

        for lineno, code in enumerate(code_lines, 1):
            if GPUI_INNER_CFG_TEST_RE.search(code):
                file_is_cfg_test = True
            if GPUI_CFG_TEST_RE.search(code):
                pending_cfg_test = True

            # Pre-compute call starts on this line: index of '(' -> scope kind
            call_open_kinds: dict[int, str] = {}
            for m in GPUI_SCOPE_CALL_RE.finditer(code):
                open_idx = m.end() - 1
                if m.group("self_sink"):
                    call_open_kinds[open_idx] = "self_sink"
                elif m.group("listener"):
                    call_open_kinds[open_idx] = "listener"
                elif m.group("update"):
                    call_open_kinds[open_idx] = "update"
                elif m.group("defer"):
                    call_open_kinds[open_idx] = "defer"

            action_starts = {
                m.start(): m.group(0) for m in GPUI_LEASE_ACTION_RE.finditer(code)
            }

            for idx, ch in enumerate(code):
                if idx in action_starts and call_scopes:
                    innermost_kind = call_scopes[-1][0]
                    in_cfg_test = file_is_cfg_test or bool(cfg_test_braces)
                    if innermost_kind == "listener" or (
                        innermost_kind in ("update", "self_sink") and not in_cfg_test
                    ):
                        raw_snippet = (
                            raw_lines[lineno - 1].strip()
                            if lineno - 1 < len(raw_lines)
                            else code.strip()
                        )
                        errors.append(
                            f"[gpui-lease] {rel_rs}:{lineno} dispatches {action_starts[idx]} "
                            f"synchronously inside {innermost_kind}(...) lease without inner .defer(...) -> {raw_snippet}"
                        )

                if ch == "{":
                    brace_depth += 1
                    if pending_cfg_test:
                        cfg_test_braces.append(brace_depth)
                        pending_cfg_test = False
                elif ch == "}":
                    if cfg_test_braces and cfg_test_braces[-1] == brace_depth:
                        cfg_test_braces.pop()
                    if brace_depth > 0:
                        brace_depth -= 1
                elif ch == "(":
                    paren_depth += 1
                    kind = call_open_kinds.get(idx)
                    if kind is not None:
                        call_scopes.append((kind, paren_depth))
                elif ch == ")":
                    if call_scopes and call_scopes[-1][1] == paren_depth:
                        call_scopes.pop()
                    if paren_depth > 0:
                        paren_depth -= 1
                elif ch == ";" and pending_cfg_test and not cfg_test_braces:
                    # e.g. #[cfg(test)] mod tests;
                    pending_cfg_test = False

    return errors


def check_python_ast(repo_root: Path | None = None) -> list[str]:
    base_root = repo_root if repo_root is not None else REPO_ROOT
    errors: list[str] = []
    for sub in ("tools/v3", "tests/e2e", "scripts"):
        root = base_root / sub
        if not root.is_dir():
            continue
        for py_path in sorted(root.rglob("*.py")):
            if "__pycache__" in py_path.parts:
                continue
            rel_py = py_path.relative_to(base_root).as_posix()
            try:
                source = py_path.read_text(encoding="utf-8")
                with warnings.catch_warnings(record=True) as caught:
                    warnings.simplefilter("always", SyntaxWarning)
                    ast.parse(source, filename=rel_py)
                for w in caught:
                    if issubclass(w.category, SyntaxWarning):
                        errors.append(
                            f"[py-ast] {rel_py}:{w.lineno}: SyntaxWarning: {w.message}"
                        )
            except (SyntaxError, UnicodeDecodeError) as exc:
                errors.append(f"[py-ast] {rel_py}: {exc}")
    return errors


def check_entry_configs(repo_root: Path | None = None) -> list[str]:
    base_root = repo_root if repo_root is not None else REPO_ROOT
    errors: list[str] = []
    forbidden_patterns = (
        re.compile(r"\./src-tauri\b"),
        re.compile(r"\bsrc-tauri/(?:Cargo\.toml|tauri\.conf\.json)\b"),
        re.compile(r"\btauri-action\b"),
        re.compile(r"\btauri\s+(?:dev|build)\b"),
    )

    cargo_toml = base_root / "Cargo.toml"
    if cargo_toml.is_file():
        text = cargo_toml.read_text(encoding="utf-8", errors="replace")
        text_no_exclude = re.sub(
            r"exclude\s*=\s*\[[^\]]*\]", "", text, flags=re.DOTALL
        )
        for pat in forbidden_patterns:
            if pat.search(text_no_exclude):
                errors.append(
                    f"[config] Cargo.toml contains unarchived Tauri reference matching {pat.pattern}"
                )

    for retired in ("src", "src-tauri", "archive", "package.json", "node_modules"):
        if (base_root / retired).exists():
            errors.append(
                f"[config] Retired legacy path exists at repo root: {retired}"
            )

    targets: list[Path] = [
        base_root / "run.bat",
        base_root / "build.bat",
    ]
    wf_dir = base_root / ".github" / "workflows"
    if wf_dir.is_dir():
        targets.extend(sorted(wf_dir.glob("*.yml")))
        targets.extend(sorted(wf_dir.glob("*.yaml")))

    for cfg in targets:
        if not cfg.is_file():
            continue
        rel = cfg.relative_to(base_root).as_posix()
        text = cfg.read_text(encoding="utf-8", errors="replace")
        for pat in forbidden_patterns:
            if pat.search(text):
                errors.append(
                    f"[config] {rel} contains unarchived Tauri reference matching {pat.pattern}"
                )
        if rel == ".github/workflows/release.yml" and "--locked" in text:
            m = re.search(r'(?m)^\s*file_pattern\s*:\s*["\']?([^"\'\r\n]+)["\']?', text)
            if m and "Cargo.toml" in m.group(1) and "Cargo.lock" not in m.group(1):
                errors.append(
                    f"[config] {rel} commits bumped Cargo.toml without Cargo.lock while building with --locked"
                )
    return errors


def _find_orphan_secondary_targets(repo_root: Path | None = None) -> list[str]:
    base_root = (repo_root if repo_root is not None else REPO_ROOT).resolve()
    active_paths: set[str] = set()
    for env_key in ("CARGO_TARGET_DIR", "COMFYVIEW_E2E_CARGO_TARGET_DIR"):
        raw = os.environ.get(env_key, "").strip()
        if raw:
            try:
                active_paths.add(Path(raw).resolve().as_posix().lower())
            except OSError:
                pass
    orphans: list[str] = []
    for cand in sorted(base_root.glob("target_*")):
        if not cand.is_dir():
            continue
        if cand.resolve().as_posix().lower() not in active_paths:
            orphans.append(cand.name)
    return orphans


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    checks = (
        ("markdown-links", check_markdown_links),
        ("rust-stubs-and-sockets", check_rust_stubs_and_sockets),
        ("gpui-lease-hazards", check_gpui_lease_hazards),
        ("python-ast", check_python_ast),
        ("entry-configs", check_entry_configs),
    )
    all_errors: list[str] = []
    for name, fn in checks:
        errs = fn()
        status = "PASS" if not errs else f"FAIL ({len(errs)})"
        print(f"[guardrail] {name:24s} {status}")
        all_errors.extend(errs)

    if all_errors:
        print("\nGuardrail violations:")
        for err in all_errors:
            print(f"  - {err}")
        return 1
    orphans = _find_orphan_secondary_targets()
    if orphans:
        print(
            "[guardrail-note] Orphaned secondary target dir(s) at repo root "
            f"(auto-cleaned by scripts/verify.ps1): {', '.join(orphans)}"
        )
    print("\nAll repository guardrails passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
