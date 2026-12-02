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
UNQUALIFIED_BIND_RE = re.compile(r"(?<!::)\bTcpListener::bind\s*\(")
TOKIO_LISTENER_IMPORT_RE = re.compile(
    r"\buse\s+(?:::)?tokio::(?:net::(?:TcpListener\b|\{[^;]*\bTcpListener\b[^;]*\}|\*)"
    r"|\{[^;]*\bnet::(?:TcpListener\b|\{[^;]*\bTcpListener\b[^;]*\}|\*)[^;]*\})"
)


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


def check_rust_stubs_and_sockets() -> list[str]:
    errors: list[str] = []
    rust_roots = [REPO_ROOT / "apps", REPO_ROOT / "crates", REPO_ROOT / "nas-feed"]

    for root in rust_roots:
        if not root.is_dir():
            continue
        for rs_path in sorted(root.rglob("*.rs")):
            rel_rs = rs_path.relative_to(REPO_ROOT).as_posix()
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
            imports_tokio_listener = bool(TOKIO_LISTENER_IMPORT_RE.search(stripped_source))

            for lineno, raw_line, code in stripped_lines:
                if RUST_STUB_RE.search(code):
                    errors.append(
                        f"[rust-stub] {rel_rs}:{lineno} contains forbidden stub/ignore -> {raw_line.strip()}"
                    )

                if TOKIO_BIND_RE.search(code) or (
                    imports_tokio_listener and UNQUALIFIED_BIND_RE.search(code)
                ):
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
