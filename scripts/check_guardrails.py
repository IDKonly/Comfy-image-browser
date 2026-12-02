"""Deterministic repository guardrails for ComfyView (100% Python 3.12 stdlib).

Checks:
1. Active Markdown links resolve on disk (relative and workspace file:/// links).
2. Zero #[ignore], todo!(), or unimplemented!() stubs in active Rust crates.
3. Zero tokio::net::TcpListener::bind() (qualified or imported) across apps/, crates/, and nas-feed/ (including tests).
4. Valid Python AST syntax across tools/v3/, tests/e2e/, and scripts/.
5. Zero unarchived src-tauri / Tauri CLI references in active entrypoints and CI workflows.
"""

from __future__ import annotations

import ast
import re
import sys
from pathlib import Path
from urllib.parse import unquote

REPO_ROOT = Path(__file__).resolve().parent.parent

LINK_RE = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
INLINE_CODE_RE = re.compile(r"`[^`]*`")
RUST_STUB_RE = re.compile(r"#\s*\[\s*ignore\b|\btodo!\s*\(|\bunimplemented!\s*\(")
TOKIO_BIND_RE = re.compile(r"\btokio::net::TcpListener::bind\s*\(")
TOKIO_USE_STMT_RE = re.compile(r"\buse\s+(?:::)?tokio::([^;]+);")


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


def _active_markdown_files() -> list[Path]:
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
        p = REPO_ROOT / rel
        if p.is_file():
            files.append(p)
    docs_dir = REPO_ROOT / "docs"
    if docs_dir.is_dir():
        files.extend(sorted(docs_dir.glob("*.md")))
        adr_dir = docs_dir / "adr"
        if adr_dir.is_dir():
            files.extend(sorted(adr_dir.glob("*.md")))
        agents_dir = docs_dir / "agents"
        if agents_dir.is_dir():
            files.extend(sorted(agents_dir.glob("*.md")))
    return files


def check_markdown_links() -> list[str]:
    errors: list[str] = []
    repo_posix_lower = REPO_ROOT.resolve().as_posix().lower()
    file_prefix = f"file:///{repo_posix_lower}/"

    for md_path in _active_markdown_files():
        rel_md = md_path.relative_to(REPO_ROOT).as_posix()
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
                        resolved = (REPO_ROOT / sub_rel).resolve()
                        if not resolved.exists():
                            errors.append(
                                f"[links] {rel_md}:{lineno} broken workspace link -> {target}"
                            )
                    # Ignore external file:/// paths outside this repo (e.g. ~/.gemini artifacts)
                    continue
                resolved = (md_path.parent / unquoted).resolve()
                if not resolved.exists():
                    errors.append(
                        f"[links] {rel_md}:{lineno} broken relative link -> {target}"
                    )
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


def check_python_ast() -> list[str]:
    errors: list[str] = []
    for sub in ("tools/v3", "tests/e2e", "scripts"):
        root = REPO_ROOT / sub
        if not root.is_dir():
            continue
        for py_path in sorted(root.rglob("*.py")):
            if "__pycache__" in py_path.parts:
                continue
            rel_py = py_path.relative_to(REPO_ROOT).as_posix()
            try:
                source = py_path.read_text(encoding="utf-8")
                ast.parse(source, filename=rel_py)
            except (SyntaxError, UnicodeDecodeError) as exc:
                errors.append(f"[py-ast] {rel_py}: {exc}")
    return errors


def check_entry_configs() -> list[str]:
    errors: list[str] = []
    forbidden_patterns = (
        re.compile(r"\./src-tauri\b"),
        re.compile(r"\bsrc-tauri/(?:Cargo\.toml|tauri\.conf\.json)\b"),
        re.compile(r"\btauri-action\b"),
        re.compile(r"\btauri\s+(?:dev|build)\b"),
    )

    cargo_toml = REPO_ROOT / "Cargo.toml"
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
        if (REPO_ROOT / retired).exists():
            errors.append(
                f"[config] Retired legacy path exists at repo root: {retired}"
            )

    targets: list[Path] = [
        REPO_ROOT / "run.bat",
        REPO_ROOT / "build.bat",
    ]
    wf_dir = REPO_ROOT / ".github" / "workflows"
    if wf_dir.is_dir():
        targets.extend(sorted(wf_dir.glob("*.yml")))
        targets.extend(sorted(wf_dir.glob("*.yaml")))

    for cfg in targets:
        if not cfg.is_file():
            continue
        rel = cfg.relative_to(REPO_ROOT).as_posix()
        text = cfg.read_text(encoding="utf-8", errors="replace")
        for pat in forbidden_patterns:
            if pat.search(text):
                errors.append(
                    f"[config] {rel} contains unarchived Tauri reference matching {pat.pattern}"
                )
    return errors


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    checks = (
        ("markdown-links", check_markdown_links),
        ("rust-stubs-and-sockets", check_rust_stubs_and_sockets),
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
    print("\nAll repository guardrails passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
