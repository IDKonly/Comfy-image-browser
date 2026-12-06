# ComfyView - Progress & Roadmap

## 🎯 Current Status (2026-12-07 — v0.6.0 Release: Phase 0~2, M2.4 & Post-M2.4 Hygiene Complete)

### ✅ Completed (Hybrid Modernization & GPUI Re-implementation)
- **Phase 0 (`M0`, commit `f1856fa`) — 실험 격리·폐기 제거·하네스·Workspace**:
  - `Preference Lab`·`lab_cli`·구 `src-tauri/src/*.py` 20개·`tools/autoloop/`·`tools/multicast/`를 `experiments/`로 격리.
  - 폐기 대상 `Twitter (X)` 연동 및 구 `Generator` 완전 제거.
  - `vite.config.ts` 포트(`1420`/`1421`) 충돌 및 `test.exclude` 누락 수정으로 `npx vitest run` 단독 무행(non-hanging) 실행 복구.
  - 루트 Cargo Workspace(`crates/comfy-core`, `crates/prompt-engine`, `crates/mobile-core`, `nas-feed`, 이후 `apps/comfyview-gpui` 합류) 구성.
- **Phase 1 (`M1.1`–`M1.4`, commits `99f20d8`, `020b9ef`, `c90fe9a`, `132f248`, `671cbd5`, `424372b`, `7791df6`, `86fa498`, `487762e`) — Rust 코어 이관·상주 ML 워커·Phase 1 기준선**:
  - `crates/comfy-core`: 단일 `app_data_dir()/settings.json` 원자적 저장 + Keychain 시크릿 + 1회 자동 이관, SQLite `v3`(`.image_manager_v3.db`, `image_raw` 분리, `image_tags`, FTS5 `image_fts`, `DbState::read`), `Rayon` 스캐너·증분 워처(`_Trash`/`_Keep` 재귀 제외), 메타데이터/WebP EXIF/PNG 후행 청크, `ThumbScheduler`(`fast_image_resize` SIMD + JPEG DCT + `.part` 안전화 + 취소 토큰), `MoveBatchResult`·`validate_path`·`app_data_dir()/app.log`, Tauri `async fn` + `spawn_blocking` 전환.
  - `crates/prompt-engine` & `tools/v3/ml_worker.py`: 태그/규칙/재조합/ComfyUI HTTP 100% Rust SSOT 통일, `Pipeline` → `Workshop` Batch 흡수 + `compute_reach` 단일 경로화, `Tag Classifier` → `Tag Taxonomy` 리브랜딩, 상주 PyTorch JSON-RPC 2.0 워커(유휴 VRAM 자동 언로드, Win32 Job Object `KILL_ON_JOB_CLOSE` 즉시 취소, `from_utf8_lossy` 스트리밍, 원자적 롤백).
  - `crates/mobile-core` & `nas-feed`: `#[path]` 인클루드 제거, `behind_host_guard`·`upload.rs` 사전 검증·`mobile_auth` per-IP 레이트리밋/세션 HMAC·`ReaderStream`·`mobile_index.html` `refillAbove` 레이아웃 스래싱 제거.
  - Phase 1 React 최소 핫픽스(`86fa498`) + 코어 연결(`487762e`) 및 Phase 1 Tauri 릴리스 벤치마크([docs/benchmarks_phase1_tauri.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/benchmarks_phase1_tauri.md)) 확보.
- **Phase 2 (`M2.0`–`M2.3`, commits `44f70c9`, `845817c`, `053df39`, `ce5c451`, `da90622`) — GPUI 네이티브 재구현**:
  - `M2.0` PoC 게이트 5종 실증 통과(Windows 한글 IME, `SelectableText`, 10k+ 가상 Masonry & GPU `RenderImage` LRU, `smol`+`tokio` 공존, `rfd` HWND + OLE 드롭).
  - `apps/comfyview-gpui`: Zero-Copy 3단계 GPU 파이프라인(`ThumbScheduler::request_rgba` → `RenderImage` BGRA → `TextureLruCache`), 4대 평탄화 뷰(`Single`, `Batch`, `Triage`, `Compare`), `Prompt Studio`(`Workshop`+Batch, `Tag Taxonomy`, `Recombiner`, `AI Composer`), `Image Tools`(`Batch Crop`, `Converter`, `Shrink`), `Folder Actions` 확인 메뉴(`Auto-Classify`, `Move NSFW`, `Move to NAS`), `Settings`/`OpenFolder`/`NasMove` 네이티브 다이얼로그 구현.
- **E2E Suite & Tier 5 적대적 하드닝 (`da69b12`, `3e95dc4`, `badf96e`)**:
  - 독립 Opaque-box E2E 스위트(`tests/e2e`, Tiers 1–4 `126/126` + 자가 검증 `38/38`) 전수 통과 및 화이트박스 Tier 5 적대적 경합/보안/경로 결함 12건 하드닝 완료.
- **Milestone `M2.4` — 실측 벤치마크·아카이브·문서 동기화·최종 정량평가 보고서**:
  - Phase 2 GPUI vs Phase 1 Tauri 실측 비교 벤치마크([docs/benchmarks_phase2_gpui.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/benchmarks_phase2_gpui.md)) 완료.
  - `run.bat`/`build.bat` GPUI 전용 전환 및 `src-tauri/` 아카이브(`8a733b4`) 후, 후속 Tier-3 정리에서 레거시 React/Node(`src/`, `package.json`, `node_modules`) 및 `archive/`/`docs/archive/`를 Git 이력으로 완전 은퇴시켜 순수 Rust + Python 저장소로 전환(`766/766` Rust + `40/40` Python + `5/5` `--poc-verify` + `126/126` E2E 체계 유지).
  - [GEMINI.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/GEMINI.md), [docs/architecture.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/architecture.md), [README.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/README.md), [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md), [docs/quantitative_evaluation_report.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/quantitative_evaluation_report.md) 최신화 완료.

### 📜 Historical Milestones (Pre-Phase 0 Baseline)
- **Review patch round (2026-10-16)** — `code_review_and_strategy_report.md` 반영(썸네일 큐 참조 카운트/우선순위, `DbState::read` 읽기 풀, `async fn` 전환, libwebp/iTXt 변환기, `ModalLayout`/`ToolShell`, `App.tsx` 훅 분리 등).
- **Code Audit & Security Optimization (2026-04-18)** — `code_review_report_20260418.md` (Git 이력 `8260f27` 보존), `validate_path`([crates/comfy-core/src/paths.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/paths.rs)) 도입, DB 싱글톤 상태화.
- **Core Capabilities** — `Rayon` 멀티스레드 메타데이터 파싱, Spread Indexing & 50장 단위 실시간 청크 동기화, Filter Merging & Tag Refining, Undo(`Ctrl+Z`), Batch Crop.

### 🚧 Ongoing & Next Steps (Non-Blocking Hygiene)
- [docs/deferred_todo.md](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/docs/deferred_todo.md)의 `TODO-DEF-01`–`TODO-DEF-07` `7/7`건 완료, `Prompt Studio` / `Image Tools` 비재진입(non-reentrant) GPUI entity lease 수정·실행 스크린샷 검증 완료, 및 전체 워크스페이스 `cargo fmt --check` + `cargo clippy --workspace --all-targets` `0`경고 게이트([verify.ps1](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/scripts/verify.ps1) / CI) 적용 완료.
- **Post-M2.4 모듈화 및 `v0.6.0` 릴리즈 정비 (`eda0f65`~`v0.6.0`)**: 대형 Rust 단일 파일(`apps/comfyview-gpui/src/main.rs` → `shell/*` + `poc_runner.rs`, `prompt_studio/workshop.rs` → `workshop/*`, `crates/mobile-core/src/server.rs` → `server/*`) 분할 및 임시 `target_*` 자동 정리 적용, 워크스페이스 전체 크레이트 버전 `0.6.0` 통일, CI Python 테스트 의존성·빈 `APPDATA` 가드 보강, 및 GitHub Actions 자동 릴리즈(`comfyview-gpui-windows-x64.zip` + `nas-feed-linux-x64.tar.gz`) 파이프라인 정비를 완료했습니다. 후속 기능 개발과 CI 위생 가드레일(Git 추적 링크 검사, GPUI lease 정적 검사, worktree 공유 타깃 fallback)을 지속 유지합니다.
