# 시스템 아키텍처 (Architecture)

ComfyView는 수만 장 이상의 AI 생성 이미지 라이브러리에서 발생하던 Tauri IPC 직렬화 병목, WebView 이중 디코딩, 분산 설정/규칙 드리프트를 해소하기 위해 **공유 Rust Cargo 워크스페이스 + 네이티브 GPUI 데스크톱 앱** 구조로 재구축되었습니다. 이 문서는 현재 프로덕션 아키텍처의 모듈 경계, 데이터 흐름, 미디어 파이프라인, 런타임 브리지 및 격리/보관 정책을 설명합니다.

---

## 1. Cargo 워크스페이스 및 모듈 경계 (Workspace & Module Boundaries)

루트 [Cargo.toml](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/Cargo.toml)은 단일 프로세스 네이티브 데스크톱 앱과 공유 도메인 크레이트, 독립 NAS 서버를 하나의 워크스페이스로 통합합니다.

| 구성 요소 | 경로 | 역할 및 경계 |
| :--- | :--- | :--- |
| **GPUI 데스크톱 앱** | [apps/comfyview-gpui](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui) | `gpui-kit 0.11.0` (`Direct3D 11.1`) 기반 단일 프로세스 네이티브 UI. `Single` / `Batch` / `Triage` / `Compare` 4대 평탄화 뷰, `Prompt Studio`, `Image Tools`, `Folder Actions` 확인 메뉴 및 Win32 IME/OLE/`rfd` HWND 통합 제공. |
| **도메인 코어** | [crates/comfy-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core) | 통합 설정/시크릿, SQLite `v3` + FTS5 인덱스, `Rayon` 스캐너/증분 워처, PNG/JPEG/WebP 메타데이터 파서, `ThumbScheduler`, `file_ops`, `crop`/`convert`/`shrink`/`compare`/`nsfw`, NAS 클라이언트/어시스트, `app.log` 로깅. |
| **프롬프트·ML 엔진** | [crates/prompt-engine](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/prompt-engine) | 와일드카드 필터·재조합(`recombine`)·`Tag Taxonomy`·`Workshop` 배치·`compute_reach` 단일 Rust SSOT, `reqwest` 기반 ComfyUI HTTP 클라이언트, 상주 `ml_worker.py` JSON-RPC 2.0 브리지([ml_bridge.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/prompt-engine/src/ml_bridge.rs)). |
| **모바일 피드 코어** | [crates/mobile-core](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core) | `FeedHost` 트레이트 기반 Axum 모바일 피드 서버([server.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core/src/server.rs)), 인증/레이트리밋([auth.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core/src/auth.rs)), 모바일 SPA([mobile_index.html](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/mobile-core/src/mobile_index.html)). |
| **독립 NAS 피드** | [nas-feed](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/nas-feed) | PC 종료 상태에서도 NAS/Docker에서 동작하는 standalone Axum 바이너리. `mobile-core`와 `comfy-core`를 직접 의존해 `#[path]` 인클루드 없이 동일 서버/보안 가드 공유. |
| **상주 PyTorch ML 워커** | [tools/v3/ml_worker.py](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/tools/v3/ml_worker.py) | `AI Composer` 전용 CUDA 추론/재학습 상주 JSON-RPC 2.0 데몬(비-ML 스크리닝 및 ComfyUI HTTP는 `prompt-engine`으로 100% 이관). |
| **실험 격리** | [experiments](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/experiments) | `preference-lab/`, `py/`(구 `src-tauri/src/*.py` 20개), `autoloop/`, `multicast/`. 워크스페이스 `exclude`로 프로덕션 빌드에서 격리. |
| **아카이브** | [archive/src-tauri](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/archive/src-tauri) | Phase 1 Tauri v2 어댑터 보관소(`exclude` 지정). 레거시 React 테스트([src](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/src))는 `npx vitest run` 회귀 기준선으로만 유지. |

---

## 2. Zero-Copy 3단계 GPU 미디어 파이프라인 & 가상화

기존 Phase 1의 7단계 경로(`원본 디코드 → 리사이즈 → JPEG 인코드 → 디스크 .jpg 쓰기 → asset:// HTTP → WebView 2차 디코드 → GPU 업로드`)를 제거하고, `apps/comfyview-gpui` 내부에서 **3단계 Zero-Copy 파이프라인**으로 직접 GPU 텍스처를 생성합니다.

1. **스케줄링 및 축소 디코드 ([thumbnails.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/thumbnails.rs))**: `ThumbScheduler::request_rgba`가 `Main > Visible > Prefetch` 3단계 우선순위 큐, 단일 비행(single-flight) 중복 제거, `ThumbCancelToken` 협력 취소를 적용하고, JPEG DCT 스케일 디코드 + `fast_image_resize`(SIMD)로 목표 해상도 RGBA8 버퍼를 생성합니다(디스크 `.jpg`/`.part` 파일 생성 `0`건).
2. **GPU 텍스처 LRU ([masonry.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/masonry.rs), [elements/mod.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/mod.rs))**: `rgba_buffer_to_render_image`가 RGBA→BGRA 채널 스와즐 후 `Arc<RenderImage>`로 래핑해 바운드된 `TextureLruCache`(기본 `512` 엔트리 / `256 MiB`)에 적재하며 Direct3D 11.1 렌더러에 직접 전달합니다.
3. **커스텀 GPUI `Element` 가상화**:
   - [MasonryGrid](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/masonry_grid.rs): `MasonryLayout` 컬럼 높이 히스테리시스 + 열별 이진 탐색(`O(cols · log(N/cols))`)으로 10k+ 라이브러리에서도 가시 타일만 페인트합니다.
   - [ZoomPan](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/zoom_pan.rs), [ComparePane](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/compare_pane.rs), [BatchCropCanvas](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/batch_crop_canvas.rs), [TagPickerGrid](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/elements/tag_picker_grid.rs): 커서 앵커 줌/팬, 2-up/4-up Compare 동기화 및 C↔D 비교, 스마트 스냅 다중 크롭 캔버스, 가변 폭 태그 칩 행 패킹 가상화를 네이티브 GPUI 페인트 사이클로 처리합니다.

---

## 3. 데이터 영속성, 인덱싱 및 설정/보안

### 3.1 SQLite `v3` 스키마 및 동시성 ([db.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/db.rs))
- **클린 스키마 (`.image_manager_v3.db`)**: `images` 메인 B-tree에 정규화 경로(`COLLATE NOCASE`), `width`/`height`, `batch_key`, `has_metadata`/`has_enhanced`/`is_nsfw`, 요약 프롬프트만 저장해 페이지 오버플로를 차단합니다. 대용량 원문 JSON은 `image_raw`와 `image_prompts`로 분리(out-of-line)하고, 태그는 `image_tags` (`WITHOUT ROWID`), 문자열 검색은 FTS5 trigram(`image_fts`, 1–2자 `LIKE` 폴백)으로 처리합니다.
- **읽기/쓰기 분리 (`DbState::read`)**: WAL 모드에서 최대 4개의 유휴 읽기 전용 커넥션 풀(`PRAGMA query_only = ON`)을 통해 검색·유사도·자동완성·배치 키 조회가 백그라운드 인덱서의 쓰기 락과 경합하지 않습니다. `clear_database`는 `auto_vacuum = INCREMENTAL` + `wal_checkpoint(TRUNCATE)`로 락 점유를 최소화합니다.
- **경로·스코프 무결성 ([paths.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/paths.rs))**: 모든 경로는 저장 전 `normalize_path`(`\` → `/`, `C:/`·`/`·UNC `//server/share` 보존) 및 `scope_bounds` 기반 범위 질의로 정규화되어 `images_backup` 오매칭이나 Windows 대소문자 불일치를 원천 차단합니다.

### 3.2 통합 설정·시크릿·로그
- **단일 설정 파일 ([settings.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/settings.rs))**: 과거 `localStorage`·`.settings.json`·`.txt` 등에 흩어져 있던 사용자 설정, 단축키, 필터/프리셋을 `app_data_dir()/settings.json` 단일 JSON으로 통합해 임시 파일 쓰기 + 경로별 락 + 원자적 rename으로 저장하며, 구버전 설정에 대해 1회 멱등 자동 이관(`migrate_legacy_settings_once`)을 수행합니다.
- **시크릿 & 로그**: 비밀번호/토큰은 [secrets.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/secrets.rs)가 OS 키체인(`com.comfyview.app`)에만 보관하며, 앱 로그는 [logging.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/logging.rs)를 통해 `app_data_dir()/app.log`에 기록됩니다.

---

## 4. 비동기 런타임 브리지 & 프롬프트/ML 워커

- **`smol` + `tokio` 런타임 브리지 ([tokio_bridge.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/tokio_bridge.rs), [mobile_host.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/mobile_host.rs))**: GPUI의 `smol` 포그라운드 실행기와 독립 `tokio` 멀티스레드 런타임이 `AppTokioRuntime`으로 공존합니다. `mobile-core` Axum 서버(`behind_host_guard`, 세션 HMAC, per-IP 레이트리밋, `ReaderStream` 스트리밍), `nas_client`/`nas_assist`, `comfy_http`, `ml_bridge`가 모두 `tokio` 상에서 실행되고 `async-channel` / `oneshot`으로 UI 엔티티와 무경합 통신합니다.
- **프롬프트 엔진 & 상주 ML 워커 ([ml_bridge.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/prompt-engine/src/ml_bridge.rs), [ml_worker.py](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/tools/v3/ml_worker.py))**:
  - `Workshop`(구 `Pipeline` 배치 통합), `Tag Taxonomy`, `Recombiner`, `compute_reach`, ComfyUI HTTP(`comfy_http.rs`) 및 비-ML 스크리닝은 100% Rust로 실행되어 Python 콜드스타트를 제거했습니다.
  - PyTorch CUDA가 필요한 `AI Composer`만 상주 JSON-RPC 2.0 워커 1개로 유지하며, 유휴 타임아웃 시 GPU VRAM 자동 언로드(`unload_vram`), Win32 Job Object(`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)를 통한 즉시 취소(`0` 잔존 `python.exe`), `from_utf8_lossy` CP949 허용 stderr 스트리밍, 원자적 스냅샷 롤백을 보장합니다.

---

## 5. 상태 관리, 파일 안전성 & 보관/격리 정책

- **인-프로세스 상태 및 입력 ([app_state.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/app_state.rs), [ime.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/apps/comfyview-gpui/src/ime.rs))**: `LibraryViewModel`과 `SessionViewModel`이 `Arc` 기반 DTO를 직접 공유하며 `scan_gen` 세대 카운터로 stale 스캔/워처 경합을 차단합니다. `EscapeLayerStack`과 `is_win32_imm_composing` 가드가 모달 중 배경 단축키 누수 및 한글 IME 조합 중 오동작을 방지합니다.
- **비파괴 파일 연산 & Undo ([file_ops.rs](file:///E:/GEMINI%20workspace/Comfy%20image%20browser/crates/comfy-core/src/file_ops.rs))**: Keep/Trash/폴더 이동은 `_Trash`/`_Keep` 재귀 제외 및 `validate_path` 검증 후 `MoveBatchResult { moved, failed }`를 반환해 부분 실패 시에도 정확한 항목만 `UndoStack`(최대 50건)과 DB에 반영합니다. `Auto-Classify`, `Move NSFW`, `Move to NAS`는 확인 단계가 있는 `Folder Actions` 드롭다운으로 통합되었습니다.
- **보관/격리 경계**: `experiments/`(Preference Lab 및 구 `.py` 스크립트)와 `archive/src-tauri/`(Phase 1 Tauri 어댑터)는 워크스페이스 빌드 대상에서 제외되어 프로덕션 코드와 물리적·논리적으로 분리됩니다.

