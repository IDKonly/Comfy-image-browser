# Agent Instructions

## Navigation Pointers
- **Project overview, workspace map, commands & Windows gotchas**: [GEMINI.md](./GEMINI.md)
- **Code review & architectural invariants**: [CODING_STANDARDS.md](./CODING_STANDARDS.md) (read when reviewing diffs or changing concurrency, SQLite, Win32, file ops, GPUI rendering/scrollbars/overlays, or `VisualTestContext` tests)

## Codebase Knowledge Graph (`codebase-memory-mcp`)
- Project identifier: `E-GEMINI-workspace-Comfy-image-browser`
- Pass `limit=15`, glob `file_pattern` (`*.rs`, `*apps/comfyview-gpui*`, `*tools/v3/*.py`), and/or `label` (`Function`, `Method`) to `search_graph`, and prefer BM25 `query` over regex `name_pattern` unless regex is required (`name_pattern` attaches bulky structural fingerprint hashes that spill tool output to disk, and tracked JSON datasets under `experiments/multicast/*.json` & `tools/v3/kb/*.json` account for `~95%` of `Variable` nodes; Cypher `query_graph` does not support `split()`).
- Re-indexing with `mode="moderate"`/`"fast"` auto-excludes `tools/`, `tests/e2e/`, and `scripts/` (unlike `mode="full"`); use `git grep -n` directly for literals, configs, or when Python/script files are absent from the graph.

## Agent Skills Configuration
- **Issue tracker**: Local markdown specs and tickets under `.scratch/<feature-slug>/`. See [docs/agents/issue-tracker.md](./docs/agents/issue-tracker.md).
- **Triage labels**: Canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See [docs/agents/triage-labels.md](./docs/agents/triage-labels.md).
- **Domain docs**: Single-context (`GLOSSARY.md` and `docs/adr/`). See [docs/agents/domain.md](./docs/agents/domain.md).
