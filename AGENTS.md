# Agent Instructions

## Navigation Pointers
- **Project overview, workspace map, commands & Windows gotchas**: [GEMINI.md](./GEMINI.md)
- **Code review & architectural invariants**: [CODING_STANDARDS.md](./CODING_STANDARDS.md) (read when reviewing diffs or changing concurrency, SQLite, Win32, file ops, or GPUI rendering)
- **Architecture & evaluation docs**: [docs/architecture.md](./docs/architecture.md), [docs/ux_guidelines.md](./docs/ux_guidelines.md), [docs/quantitative_evaluation_report.md](./docs/quantitative_evaluation_report.md), [docs/deferred_todo.md](./docs/deferred_todo.md)

## Codebase Knowledge Graph (`codebase-memory-mcp`)
- Project identifier: `E-GEMINI-workspace-Comfy-image-browser`
- Pure Rust + Python workspace: `apps/comfyview-gpui/`, `crates/comfy-core/`, `crates/prompt-engine/`, `crates/mobile-core/`, `nas-feed/`, `tools/v3/`, `tests/e2e/`, `scripts/`.
- Isolated experimental directory: `experiments/` (excluded from default Cargo workspace builds). Legacy Phase 1 React/Node/Tauri files have been retired to git history (`8a733b4`).

## Agent Skills Configuration
- **Issue tracker**: Local markdown specs and tickets under `.scratch/<feature-slug>/`. See [docs/agents/issue-tracker.md](./docs/agents/issue-tracker.md).
- **Triage labels**: Canonical labels (`needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`). See [docs/agents/triage-labels.md](./docs/agents/triage-labels.md).
- **Domain docs**: Single-context (`GLOSSARY.md` and `docs/adr/`). See [docs/agents/domain.md](./docs/agents/domain.md).
