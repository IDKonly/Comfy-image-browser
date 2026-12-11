# ComfyView GPUI 코드 리뷰 — UI/UX · 기능 · 성능 (2026-12-09)

> **범위:** `apps/comfyview-gpui`의 핵심 경로 — 앱 상태(`app_state.rs`) → 셸(`shell.rs`) → Keep/Trash/Undo(`shell/actions.rs`) → 스캔·워처 반영(`shell/scanning.rs`) → `MasonryGrid`/`MasonryState` → 단일 뷰어(`views/single.rs`, `elements/zoom_pan.rs`) → DB 조회(`crates/comfy-core/src/db.rs`).
> Prompt Studio, Image Tools, 모바일 피드, Python ML 워커는 이번 리뷰에서 깊이 다루지 않았습니다.
>
> **방법:** 코드 정독 기반 정적 분석입니다. 앱 실행 재현이나 성능 측정은 하지 않았습니다. 각 항목에 확신 수준을 표시했습니다.
>
> **심각도 표기:** 🔴 높음 · 🟠 중간 · 🟡 낮음
>
> **연관 문서:** [CODING_STANDARDS.md](../CODING_STANDARDS.md), [ux_guidelines.md](./ux_guidelines.md), [quantitative_evaluation_report.md](./quantitative_evaluation_report.md)

---

## 목차

1. [잘한 점](#1-잘한-점)
2. [고쳐야 할 부분 (버그·결함)](#2-고쳐야-할-부분-버그결함)
3. [성능 문제](#3-성능-문제)
4. [UI/UX 문제](#4-uiux-문제)
5. [살펴보아야 할 부분 (확인 필요)](#5-살펴보아야-할-부분-확인-필요)
6. [우선순위 제안](#6-우선순위-제안)

---

## 1. 잘한 점

- **비동기 경합 방어가 대부분 잘 되어 있음.** 폴더 스캔(`scan_gen`), 원본 이미지 로딩(`full_res_gen`), 메타데이터(`metadata_gen`) 모두 세대 번호로 늦게 도착한 결과를 버립니다.
- **파일 이동이 일부 실패해도 안전함.** `MoveBatchResult { moved, failed }`에서 실제로 옮겨진 것만 Undo 스택에 올리고, 되돌리기가 일부 실패하면 실패분을 다시 스택에 넣습니다 ([actions.rs:282](../apps/comfyview-gpui/src/shell/actions.rs#L282)).
- **한글 IME 처리가 꼼꼼함.** Win32 IMM, 컴포넌트 입력의 marked text, 자체 IME 입력을 모두 검사해 조합 중인 Enter/Esc가 모달이나 단축키로 새지 않습니다.
- **그리드 가상화가 탄탄함.** 레이아웃 계산은 50k장에서 0.67ms입니다. 화면 밖 디코드 취소(`cancel_outside`), 동시 디코드 수 제한(`DecodePermit`), LRU에서 밀려난 GPU 텍스처의 `drop_image` 해제까지 갖췄습니다.
- **SQLite 설계가 적절함.** `path ... UNIQUE COLLATE NOCASE`라서 `IN (...) COLLATE NOCASE` 조회도 인덱스를 탑니다. WAL 읽기 풀을 분리했고 500개 단위로 나눠 조회합니다.
- **UX 기본기가 갖춰져 있음.** 상황별 빈 화면 안내(`Open Folder` / `Clear Filters`), 경로의 Bidi 격리(`bidi_ltr_path`), 레벨별 토스트 표시 시간(3s / 5s Undo / 7s Error), `_Trash` 안에서 영구 삭제 전 확인 창.
- **검증 체계가 좋음.** `check_guardrails.py`, `VisualTestContext` 셸 테스트, 벤치마크 보고서가 갖춰져 있습니다.

---

## 2. 고쳐야 할 부분 (버그·결함)

### 2.1 🔴 썸네일 캐시 키가 "목록 위치 + 초 단위 mtime" — 잘못된 썸네일이 표시될 수 있음

**확신:** 코드로 확인 (재현은 안 함)

- `TextureKey { id, mtime, target_size }`([masonry.rs:453](../apps/comfyview-gpui/src/masonry.rs#L453))의 `id`는 **목록 위치 + 1**입니다.
  - [sidebar.rs:191](../apps/comfyview-gpui/src/views/sidebar.rs#L191), [triage.rs:173](../apps/comfyview-gpui/src/views/triage.rs#L173), [batch.rs:318](../apps/comfyview-gpui/src/views/batch.rs#L318), [shell.rs:1074](../apps/comfyview-gpui/src/shell.rs#L1074)
- `mtime`은 **초 단위**입니다 ([scanner.rs:307](../crates/comfy-core/src/scanner.rs#L307)).
- 텍스처 캐시는 폴더를 바꾸거나 목록이 바뀔 때 비워지지 않습니다. `texture_cache.clear()`를 부르는 곳은 `poc_runner` 하나뿐입니다.

**일어날 수 있는 상황**

- ComfyUI 배치 4장은 같은 초에 저장되는 일이 흔합니다. 그중 1장을 Trash하면 뒤쪽 이미지들의 `id`가 하나씩 당겨지면서, 바로 다음 이미지 자리에 **방금 지운 이미지의 썸네일이 그대로 표시**될 수 있습니다.
- 정렬을 바꾸거나 워처가 이미지를 끼워 넣을 때도 같습니다. 단일 뷰의 미리보기(`preview_tex`)도 같은 키를 씁니다.
- 위치 기반 `id`는 스크롤 앵커(`anchor_manager`)에도 쓰이므로, 삭제 후 앵커가 다른 이미지를 가리킵니다.
- 같은 초가 아닌 이미지들도 키가 전부 무효화되어 **삭제할 때마다 보이는 썸네일이 모두 다시 디코드**됩니다.

**수정 방향**

- `id`를 정규화한 경로의 해시나 DB `images.id`처럼 **이미지마다 고정된 값**으로 바꿉니다.
- mtime은 ns/ms 단위를 쓰거나 파일 크기와 함께 키에 넣습니다.

### 2.2 🔴 Keep/Trash 연타를 막지 않음

**확신:** 코드로 확인

- [execute_file_move_action](../apps/comfyview-gpui/src/shell/actions.rs#L107)에는 작업 중 플래그가 없습니다. 목록은 백그라운드 이동이 **끝난 뒤에야** 갱신됩니다.
  - Delete를 빠르게 두 번 누르거나 꾹 누르면 **같은 파일을 여러 번 옮기려다** "not found" 오류 토스트가 섞여 나옵니다. NAS에서는 더 심합니다.
  - 키보드 자동 반복(`is_held`)도 따로 걸러내지 않습니다.
- 이동이 끝난 뒤 `retain` + `clamp_current_index`만 하고 현재 위치를 보정하지 않습니다 ([actions.rs:177-181](../apps/comfyview-gpui/src/shell/actions.rs#L177)).
  - 체크한 앞쪽 이미지들을 지우면 **보고 있던 이미지가 다른 이미지로 바뀝니다.**
  - `apply_folder_delta`처럼 경로로 현재 위치를 다시 찾아야 합니다.

### 2.3 🟠 검색 중 Undo가 검색 결과에 반영되지 않음

**확신:** 코드로 확인

- Undo는 끝난 뒤 `start_folder_scan`을 부릅니다 ([actions.rs:314](../apps/comfyview-gpui/src/shell/actions.rs#L314)).
- 그런데 `ScanEvent::FolderUpdated`는 `is_searching`이면 바로 return합니다 ([scanning.rs:133](../apps/comfyview-gpui/src/shell/scanning.rs#L133)).
- **결과:** 파일은 복원됐지만 검색 결과에는 다시 나타나지 않고, "Restored N image(s)" 토스트만 뜹니다.
- 워처 변경 반영(`apply_folder_delta`)도 검색 중에는 무시합니다. 외부에서 지운 파일이 검색 결과에 남아 있다가 클릭하면 오류가 납니다.

### 2.4 🟠 검색 요청에 세대 번호가 없음

**확신:** 코드로 확인

- [execute_search](../apps/comfyview-gpui/src/shell/actions.rs#L331)와 `execute_similarity_search`에는 `scan_gen` 같은 장치가 없습니다.
- 예: 라이브러리 전체 검색 A(느림)를 시작한 뒤 필터를 지워 폴더 스캔이 도는 사이에 A가 늦게 도착하면, A의 결과가 화면을 덮어씁니다. 정렬·모델 셀렉트를 빠르게 바꿀 때도 같습니다.
- CODING_STANDARDS의 **Generation Cancellation** 규칙에 어긋납니다.

### 2.5 🟡 검색어를 지우면 모델·샘플러 필터까지 지워짐

**확신:** 코드로 확인

- 검색창을 비우면 `ClearSearchFilters`가 실행되고 ([filter_panel.rs:424-430](../apps/comfyview-gpui/src/views/filter_panel.rs#L424)), 이 액션은 모델과 샘플러 선택까지 지웁니다. 사용자는 검색어만 지울 생각이었을 가능성이 큽니다.
- "필터가 켜져 있는가"의 기준도 두 곳이 다릅니다. `execute_search`는 `search_library_folders`를 포함하고, `SearchFilterState::has_criteria`는 포함하지 않습니다.

---

## 3. 성능 문제

### 3.1 🔴 화살표 키를 한 번 누를 때마다 목록 전체를 다시 만듦

**확신:** 코드로 확인 (비용은 추정)

`NextImage`, `PrevImage`, `SelectImage`, `ToggleCheck`가 모두 `needs_view_sync = true`를 켭니다 (예: [actions.rs:572](../apps/comfyview-gpui/src/shell/actions.rs#L572)). 그러면 [flush_pending_syncs](../apps/comfyview-gpui/src/shell.rs#L1154)가 다음을 수행합니다.

| 단계 | 비용 |
|---|---|
| `prev_dims` 구성 | 아이템 N개의 경로 문자열을 복제해 HashMap 생성 |
| `sidebar.sync_state` | `MasonryItem` N개를 경로·이름 문자열과 함께 새로 생성 → `items_version` 증가 → 레이아웃 재계산 + 스크롤 앵커 재조정 |
| 크기 복원 루프 | 크기 0인 아이템마다 `path.clone()`으로 재조회 |
| `needs_compare_sync` | `library.images` 전체 복제 |

현재 이미지 표시만 바뀌면 되는 상황인데 O(N) 할당이 여러 번 일어납니다. [보고서](./quantitative_evaluation_report.md) 기준으로 10k장에서 "목록→레이아웃"이 33ms였으니, 30k장에서 키를 꾹 누르면 프레임이 밀릴 가능성이 큽니다.

**수정 방향:** 선택·현재 위치 변경은 `MasonryState::set_current_index` / `set_checked` 같은 **부분 갱신**으로 처리하고, `sync_state`는 목록이 실제로 바뀔 때만 부릅니다.

### 3.2 🔴 프레임마다 설정 전체를 복제하고 작업 대상 경로 목록을 다시 만듦

**확신:** 코드로 확인

- [shell.rs:1410-1411](../apps/comfyview-gpui/src/shell.rs#L1410)
  - `resolve_current_action_targets()`로 경로 `Vec<String>`을 만들고, `HeaderProps`, `keep_targets`, `trash_targets`에서 또 복제합니다. 전체 선택한 30k장 폴더라면 **렌더할 때마다 경로 문자열 약 10만 개**를 할당합니다.
  - `core.settings.get()`은 Mutex를 잡은 채 `AppSettings` 전체를 복제하는데, 쓰는 것은 `nsfw_tags.is_empty()` 하나입니다.
- 그리드 hover가 바뀌면 `window.refresh()`로 셸 전체가 다시 렌더되므로, **마우스를 움직이기만 해도** 이 비용이 반복됩니다.

**수정 방향:** 헤더에는 개수만 넘기고 경로는 클릭 시점에 계산합니다. 설정 값은 필요한 부분만 캐시합니다.

### 3.3 🟠 UI 스레드에서 DB 조회와 디스크 쓰기를 직접 함

**확신:** 코드로 확인 (CODING_STANDARDS §1 "Non-Blocking GPUI Foreground" 위반)

- **`FolderUpdated`** ([scanning.rs:155-216](../apps/comfyview-gpui/src/shell/scanning.rs#L155))
  - `get_batch_keys`가 **두 번** 실행됨 (`hydrate_image_dtos` + `compute_batch_map_from_db`).
  - 이어서 `get_filter_options_impl`, `settings.json` 동기 저장, 디버그 패널 갱신.
- **`MetadataChunkUpdated`** ([scanning.rs:270](../apps/comfyview-gpui/src/shell/scanning.rs#L270))
  - 인덱싱 중 청크가 들어올 때마다 전체 경로의 batch key와 필터 옵션을 다시 조회합니다.
  - 큰 폴더를 처음 열어 **인덱싱이 도는 동안 스크롤이 버벅일 가능성이 큽니다.**
- **파일 이동 완료 후** `compute_batch_map_from_db`도 UI 스레드에서 돕니다.
- **경로 대조가 O(paths × images)** ([actions.rs:117-128](../apps/comfyview-gpui/src/shell/actions.rs#L117))
  - 비교할 때마다 `normalize_path` + `to_lowercase`로 할당합니다. 500장 체크 × 30k장이면 문자열 정규화가 1,500만 번 일어납니다. HashMap 한 번이면 충분합니다.
- **동기 설정 저장** — `persist_session_settings`를 `SetColumns`([actions.rs:647](../apps/comfyview-gpui/src/shell/actions.rs#L647)), `SidebarResized`([actions.rs:657](../apps/comfyview-gpui/src/shell/actions.rs#L657)), 스캔 완료 때 직접 호출합니다. 디바운스 버전(`schedule_persist_session_settings`)이 이미 있으니 그쪽으로 통일하는 것이 좋습니다.

### 3.4 🟠 DB에 있는 크기 정보를 쓰지 않아 썸네일이 뜰 때마다 레이아웃이 다시 짜임

**확신:** 코드로 확인

- `images` 테이블에는 `width`/`height`가 저장되어 있습니다 ([db.rs:446](../crates/comfy-core/src/db.rs#L446)).
- 그런데 [hydrate_image_dtos](../apps/comfyview-gpui/src/shell.rs#L116)가 `0, 0`을 넘깁니다.
- 그래서 처음에는 모든 타일이 정사각형(`FALLBACK_RATIO = 1.0`)으로 배치되고, 썸네일이 하나 디코드될 때마다 `set_item_dims` → 전체 레이아웃 재계산이 일어나 **타일들이 출렁입니다.** 계산 비용 자체는 작고(50k에 0.67ms), 문제는 눈에 보이는 출렁임입니다.
- 첫 프레임에는 정사각형 칸에 원래 비율의 썸네일이 늘려져 그려집니다.

**수정 방향:** `get_batch_keys`가 `(batch_key, width, height)`를 함께 돌려주게 하면, 3.3의 중복 조회까지 한 번에 해결됩니다.

### 3.5 🟠 원본 이미지 디코드를 중간에 취소하지 않고 미리 불러오지도 않음

**확신:** 코드로 확인

- [load_full_res_image_async](../apps/comfyview-gpui/src/views/single.rs#L56)는 세대 번호를 **결과가 도착한 뒤에만** 확인합니다.
  - 화살표를 꾹 누르면 지나간 이미지의 4K PNG 디코드가 `spawn_blocking`에 계속 쌓입니다 (장당 약 64MB RGBA).
  - 파일을 읽은 뒤, 디코드 직전에 세대를 확인해 일찍 빠져나와야 합니다.
- 다음/이전 이미지를 **미리 불러오지(prefetch) 않습니다.** 트리아지 작업 체감 속도에 가장 크게 영향을 주는 부분입니다.
- Triage, Batch, Compare처럼 단일 뷰가 보이지 않는 모드에서도 원본을 불러옵니다 (`on_current_image_changed`가 뷰 모드를 확인하지 않음).

### 3.6 🟡 기타 작은 비용

- [resolve_batch_targets](../apps/comfyview-gpui/src/views/batch.rs#L91)는 `view_mode` 하나를 바꾸려고 `LibraryViewModel` 전체(이미지 Vec 포함)를 복제합니다.
- `MasonryGrid::paint`에서 보이는 타일마다 `MasonryItem`(문자열 2개)을 복제합니다.
- 썸네일 로드 시 로컬 경로에도 매번 `block_on(nas_assist::thumbnail)`을 거칩니다 ([shell.rs:206-208](../apps/comfyview-gpui/src/shell.rs#L206)). 매핑이 없으면 곧바로 `None`이 오긴 하지만, 디코드 슬롯을 잡은 채로 기다립니다.

---

## 4. UI/UX 문제

| 항목 | 위치 | 설명 |
|---|---|---|
| Shift+클릭이 범위 선택이 아님 | [sidebar.rs:250](../apps/comfyview-gpui/src/views/sidebar.rs#L250) | Ctrl과 Shift 모두 하나씩 토글합니다. 파일 탐색기 사용자는 Shift로 범위 선택을 기대합니다. |
| 키보드 탐색 부족 | [app_state.rs:44](../apps/comfyview-gpui/src/app_state.rs#L44) | Ctrl+A, ↑/↓(행 이동), Home/End, PgUp/PgDn, Ctrl+Shift+Z(다시 실행)가 없습니다. 그리드 타일에 키보드 포커스 링도 없습니다. |
| 체크된 항목이 있으면 Delete 대상이 바뀜 | [app_state.rs:551](../apps/comfyview-gpui/src/app_state.rs#L551) | 단일 뷰에서도 체크된 항목이 우선합니다. 화면 밖에서 체크해 둔 N장이 함께 지워질 수 있습니다. 단일 뷰 안에 "N장 선택됨" 표시나 N장 이상일 때 확인을 권합니다. |
| 이미지를 넘기면 줌이 초기화됨 | [shell.rs:1081](../apps/comfyview-gpui/src/shell.rs#L1081) | 배치 안에서 같은 부위를 비교하며 넘기는 경우가 많습니다. "줌 유지" 토글을 권합니다. |
| 오류 타일에 정보·재시도가 없음 | [masonry_grid.rs:500](../apps/comfyview-gpui/src/elements/masonry_grid.rs#L500) | "ERR" 배지만 보입니다. ComfyUI가 파일을 쓰는 도중 워처가 잡아 디코드에 실패하면 새로고침 전까지 계속 ERR로 남을 수 있습니다. 원인 툴팁과 자동 재시도를 권합니다. |
| 목록 끝에서 반응 없음 | [actions.rs:564](../apps/comfyview-gpui/src/shell/actions.rs#L564) | 마지막 장에서 →를 눌러도 아무 표시가 없습니다. 끝 안내나 순환 옵션이 필요합니다. |
| Random에 이력이 없음 | [shell.rs:164](../apps/comfyview-gpui/src/shell.rs#L164) | 랜덤 이동 후 직전 이미지로 돌아갈 방법이 없습니다. 시간 기반 난수라 같은 시점에 누르면 편향도 생깁니다. |
| 디버그 패널이 단축키를 막음 | [app_state.rs:1097](../apps/comfyview-gpui/src/app_state.rs#L1097) | 디버그 패널을 열면 탐색 키가 전부 막혀, 성능을 관찰하며 탐색하기 어렵습니다. |
| 최근 폴더가 5개뿐 | [app_state.rs:410](../apps/comfyview-gpui/src/app_state.rs#L410) | 날짜별 폴더를 쓰는 작업 방식에서는 부족합니다. |
| 최근 폴더 라벨 충돌 (작업 중인 `header.rs` 변경) | 미커밋 diff | 마지막 두 단계만 보여 주므로 `A/x/2026-12-07/_Keep`과 `B/y/2026-12-07/_Keep`이 메뉴에서 똑같이 보입니다. 이름이 겹칠 때만 한 단계 더 펼치는 방식을 권합니다. |
| 문서와 코드 불일치 | [sidebar.rs:380](../apps/comfyview-gpui/src/views/sidebar.rs#L380) | 주석은 사이드바 폭을 `180..=600`이라고 하는데, 상태 코드와 [ux_guidelines.md](./ux_guidelines.md)는 `180–800`입니다. |

---

## 5. 살펴보아야 할 부분 (확인 필요)

확신이 낮아 실제 동작 확인이 필요한 항목입니다.

1. **미리보기 텍스처를 그리드와 공유하면서 GPU에서 해제함.** [zoom_pan.rs:109](../apps/comfyview-gpui/src/elements/zoom_pan.rs#L109)의 `set_source`가 이전 `preview_image`를 `drop_image` 대기열에 넣는데, 이 텍스처는 그리드 LRU에 있는 것과 같은 `Arc<RenderImage>`입니다. 그리드가 다시 업로드하거나 한 프레임 깜빡일 수 있습니다.
2. **`h_resizable`의 `on_resize` 호출 빈도.** 드래그하는 동안 계속 호출된다면 1px 움직일 때마다 `settings.json`을 동기로 씁니다.
3. **설정 저장의 읽기-수정-쓰기 경합.** 디바운스된 세션 저장이 백그라운드에서 `store.get()` → 수정 → `update()`를 합니다. 그사이 설정 창이 저장하면 한쪽 변경이 사라질 수 있습니다. `SettingsStore`에 `update_with(|s| ...)` 같은 원자적 API를 권합니다.
4. **한글 입력 모드에서 단일 키 단축키.** 한글 상태에서 `k`, `b` 같은 키가 IME 조합으로 잡혀 단축키가 막히는지 확인이 필요합니다. 한국어 사용자가 자주 겪는 문제입니다.
5. **Shift를 눌러도 단일 키 단축키가 동작함** ([app_state.rs:1009](../apps/comfyview-gpui/src/app_state.rs#L1009)). Shift+Delete가 그냥 Trash로 동작합니다. 의도된 것인지 확인이 필요합니다.
6. **썸네일 디스크 캐시가 JPEG.** 투명 PNG는 배경이 검게 나올 수 있습니다.

---

## 6. 우선순위 제안

| 순위 | 작업 | 관련 항목 | 이유 |
|---|---|---|---|
| 1 | 썸네일 캐시 키를 고정 ID로 교체 | 2.1 | 화면에 잘못된 정보가 표시됨 |
| 2 | Keep/Trash 작업 중 잠금 + 현재 위치를 경로로 보정 | 2.2 | 오류 토스트, 의도치 않은 이미지 이동 |
| 3 | 선택·현재 위치 변경을 부분 갱신으로 처리, 프레임당 할당 제거 | 3.1, 3.2 | 키 반복·hover 시 프레임 지연 |
| 4 | 스캔·청크 처리를 백그라운드로 이동 + 크기 정보 함께 조회 | 3.3, 3.4 | 인덱싱 중 버벅임, 레이아웃 출렁임 |
| 5 | 검색에 세대 번호 추가 + 검색 중 Undo 처리 | 2.3, 2.4 | 오래된 결과가 화면을 덮어씀, 복원된 파일이 안 보임 |
| 6 | 원본 디코드 조기 취소 + 앞뒤 이미지 prefetch | 3.5 | 트리아지 체감 속도, 메모리 급증 |
