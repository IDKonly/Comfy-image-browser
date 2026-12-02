# 01: Workspace-wide non-inheritable TCP listeners and guardrail enforcement

**What to build:** Enforce Windows non-inheritable TCP socket creation (`std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std`) across the entire Rust workspace, including the standalone Mobile Feed binary (`nas-feed`) and `prompt-engine` mock HTTP test servers (`TODO-DEF-01`, `TODO-DEF-03`). Expand the deterministic repository guardrail script to reject both qualified (`tokio::net::TcpListener::bind(...)`) and imported (`use tokio::net::TcpListener; ... TcpListener::bind(...)`) direct asynchronous binds across `apps/`, `crates/`, and `nas-feed/` including `#[cfg(test)]` modules.

**Blocked by:** None (can start immediately)

**Status:** ready-for-agent

- [ ] `nas-feed` binds its listening socket via `std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std` with unchanged CLI/error/HTTP behavior and unit test coverage verifying local HTTP serving.
- [ ] All `prompt-engine` mock HTTP test listeners (`comfy_http.rs` and `composer.rs`) bind via `std::net::TcpListener::bind` -> `set_nonblocking(true)` -> `tokio::net::TcpListener::from_std`.
- [ ] `scripts/check_guardrails.py` rejects direct Tokio `TcpListener::bind` (both qualified and imported) across `apps/`, `crates/`, and `nas-feed/` including `#[cfg(test)]`, verified by self-tests in `tests/e2e/test_harness_self.py`.
- [ ] `python -X utf8 scripts/check_guardrails.py`, `cargo test -p prompt-engine -p nas-feed --locked`, and `python -X utf8 tests/e2e/run_e2e.py --probe-only -v` all pass cleanly.
