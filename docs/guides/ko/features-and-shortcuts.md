# 기능 상세 · Image Tools · 설정 · 단축키

[← README로 돌아가기](../../../README.md) · [English Version](../en/features-and-shortcuts.md)

---

## 🧭 화면 구성

- **헤더 (상단)**: Open Folder · 최근 폴더 드롭다운 · LRI/PDI Bidi 안전 경로 브레드크럼 · Recursive 토글 · 4대 보기 모드 탭(`Single · Batch · Triage · Compare`) · **Prompt Studio** · **Image Tools** · **Folder Actions** 확인 메뉴(`Auto-Classify`, `Move NSFW`, `Move to NAS`) · Debug(`Ctrl+Alt+D`) · 설정(⚙️).
- **사이드바 (좌측)**: FTS5 고급 검색창, 필터(모델·샘플러), 태그 자동완성, 썸네일 라이브러리. 폭 조절 가능.
- **메인 뷰 (중앙)**: 현재 이미지(GPU `ZoomPan`), 10k+ 가상 Masonry 그리드, 또는 2-up/4-up Compare 패널.
- **인스펙터 (우측)**: 현재 이미지의 프롬프트·네거티브·모델·샘플러·시드·해상도 등 메타데이터 및 유사도 검색(`Triage` 및 `Compare`에서는 공간 확보를 위해 자동 숨김).
- **푸터 (하단)**: 현재 위치, 파일명·용량, 인덱싱 진행률.

---

## 🖥️ 4대 보기 모드 (Single · Batch · Triage · Compare)

헤더 탭 또는 단축키로 전환하며, 모드를 바꿔도 현재 보고 있는 이미지의 포커스는 그대로 유지됩니다.

| 모드 | 단축키 | 특징 및 활용 |
|---|---|---|
| **Single** | — | 한 장을 크게 감상하며 메타데이터를 확인. 커서 앵커 GPU 줌/팬 및 상단 줌 툴바(`-25%`, `100%`, `Fit`, `200%`, `Lock Zoom`, `Batch Crop`) 지원. |
| **Batch** | `B` | 가상 스크롤 썸네일 그리드. `Space`로 다중 선택 후 일괄 Keep/Trash/이동. 수천 장을 리드미컬하게 정리할 때 적합. |
| **Triage** | `P` | 우측 인스펙터를 자동으로 숨기고 전체 폭 가상 Masonry 그리드와 고속 Keep/Trash 단축키·타일 퀵 액션으로 메타데이터 방해 없이 빠르게 선별. |
| **Compare** | `C` | 2-up / 3-up / 4-up(`A`·`B`·`C`·`D`) 동기화 비교 뷰 및 프롬프트/파라미터/워크플로 Diff 패널(`Only in A`, `Only in B`, `Shared tags`). `Auto-pair` 및 `Follow`로 유사 이미지를 자동 페어링. |

---

## 📂 탐색 · 인덱싱 · 검색

- **멀티스레드 스캐닝**: Rust `Rayon`으로 이미지와 PNG/JPEG/WebP 메타데이터를 병렬 인덱싱하고 SQLite `v3`(`.image_manager_v3.db`)에 저장합니다.
- **스프레드 인덱싱**: 수만 장 폴더를 열어도 앱이 멈추지 않습니다. **현재 보고 있는 이미지를 기준으로 양방향으로 퍼져나가며** 가까운 이미지부터 우선 인덱싱합니다.
- **실시간 청크 동기화**: 50장 단위로 즉시 DB에 반영되어, 인덱싱 도중에도 프롬프트와 검색 결과가 점진적으로 채워집니다.
- **폴더 실시간 감시 (`notify`)**: 보고 있는 폴더에 새 파일이 생성되거나 삭제되면 현재 Recursive/정렬 설정을 유지한 채 목록을 자동 갱신합니다.
- **고급 검색 & 유사도 검색**:
  - `/`로 검색창에 포커스해 프롬프트 키워드 + 모델/샘플러 필터를 조합해 즉시 검색합니다. **Search Library Folders** 옵션을 켜면 현재 폴더를 넘어 등록된 인증 폴더 전체를 검색합니다.
  - 인스펙터의 유사도 검색으로 현재 이미지의 상위 태그와 비슷한 이미지를 찾을 수 있으며, 검색 상태는 폴더 갱신 후에도 유지됩니다.

---

## 🗂️ 파일 분류 · Folder Actions · NSFW 필터

모든 기본 분류는 영구 삭제 대신 하위 폴더로 이동시키는 **비파괴적 방식**입니다.

- **Keep (`K`)**: 원본 경로 하위 `_Keep` 폴더로 이동.
- **Trash (`Delete`)**: `_Trash`로 이동. `_Trash` 내부에서 다시 Trash하면 확인 후 영구 삭제.
- **Undo (`Ctrl+Z`)**: 최근 이동 작업을 최대 50회까지 복원(`MoveBatchResult`로 부분 실패 시에도 성공 항목만 정확히 되돌림).
- **Folder Actions 확인 메뉴** (오클릭 방지를 위해 미리보기·확인 단계 제공):
  - **Auto-Classify**: 현재 폴더의 하위 폴더 이름과 이미지의 **파일명 또는 프롬프트**가 일치하면 미리보기 확인 후 해당 하위 폴더로 이동(`_Trash`/`_Keep` 내부 파일은 재귀 시에도 자동 제외).
  - **Move NSFW**: 설정된 NSFW 키워드 매칭 이미지를 미리 확인한 뒤 `nsfw` 하위 폴더로 이동.
  - **Move to NAS**: 선택한 이미지 또는 현재 이미지를 연결된 `nas-feed` 서버로 업로드·이동.

### NSFW 매칭 규칙
- **단어 경계 + 복수형** 기준: 예를 들어 `sex`는 `sex`/`sexes`에 매칭되지만 `sexy`/`unisex`에는 매칭되지 않으며, `nipple`은 `nipples`까지 포착합니다.
- **네거티브 프롬프트 제외**: 네거티브 프롬프트에 넣은 `nude` 등은 오히려 SFW 의도를 뜻하므로 양성 프롬프트와 파일명만 검사합니다.
- 키워드 목록은 **Settings → Mobile & NSFW (Content Filter)** 에서 자유롭게 편집하며, 모바일 **SFW 모드**와 공유됩니다.

---

## 🖱️ 이미지 우클릭 메뉴

- **Open file location** — 파일 탐색기에서 해당 파일 위치를 엽니다.
- **Add to Compare** — Compare 뷰 슬롯(`A`·`B`·`C`·`D`)에 즉시 배치합니다.
- **Copy image** — 이미지를 OS 클립보드에 복사합니다(다른 앱에 `Ctrl+V` 붙여넣기).
- **Move to NAS…** — 선택한 이미지를 연결된 `nas-feed` 서버로 업로드·이동합니다.
- **Copy file path** — 파일 경로를 클립보드에 복사합니다.
- **Keep / Trash (또는 Delete Permanently…)** — 즉시 `_Keep`·`_Trash`로 이동하거나 `_Trash` 내부에서 확인 후 영구 삭제합니다.
- **Find Similar (5)** — 현재 이미지의 상위 5개 태그 기준으로 유사 이미지를 즉시 검색합니다.

---

## ✂️ Image Tools (Batch Crop · Converter · Shrink)

헤더의 **Image Tools** 오버레이에서 이미지 후처리를 실행합니다.

### Batch Crop
LoRA 학습·썸네일용 다중 크롭 캔버스입니다. 스마트 스냅 가이드, 다중 영역 동시 이동/리사이즈, `1:1`·`3:2`·`16:9` 비율 프리셋, `2×2`·`3×3`·`4×4` 그리드 자동 생성, 3분할 가이드라인, 실시간 해상도(`W×H`) 배지, 배경색 지정(`Fill`)을 지원합니다.

| 단축키 | 동작 |
|---|---|
| `Mouse Drag` | 새 크롭 영역 생성 |
| `Shift + Click` | 다중 영역 선택 |
| `Shift + Drag` | 축/비율 고정 리사이즈·이동 |
| `Alt + Drag` | 스냅 가이드 무시 |
| `Ctrl + C` / `Ctrl + V` | 영역 크기 복사·붙여넣기 |
| `Delete` / `Backspace` | 선택한 영역 삭제 |

### Converter & Shrink
- **Converter**: PNG ↔ WebP(손실 품질/무손실) 일괄 변환 및 메타데이터/EXIF 보존.
- **Shrink**: 대용량 PNG 용량 최적화 및 ComfyUI 워크플로 JSON 정리.

---

## ⚙️ 설정 (Settings)

헤더의 ⚙️ 아이콘에서 3개 탭으로 구성되며 `app_data_dir()/settings.json`에 원자적으로 저장됩니다(비밀번호 토큰은 OS 키체인에만 저장).

- **General & Shortcuts**: Library Folders(인증 폴더 등록/재인덱싱), Image Cache Range, Metadata Reading, Keyboard Shortcuts(한글 IME `'Process'` 방어 포함), Database Management(전체 DB 초기화/재구축).
- **Mobile & NSFW**: Mobile Connectivity(서버 활성화, 포트, 이 PC로 제한, 접속 URL, 인증 폴더 공유) 및 Content Filter (NSFW) 키워드 편집.
- **NAS Server**: `nas-feed` 서버 URL(`http://`·`https://` 검증), 비밀번호(OS 키체인 저장), 연결 테스트.

---

## ⌨️ 기본 키보드 단축키

**Settings → General & Shortcuts** 에서 커스텀할 수 있으며, 모달·입력창·한글 IME 조합 중에는 자동으로 차단됩니다.

| 키 | 동작 |
|---|---|
| `→` / `←` | 다음 / 이전 이미지 |
| `K` | Keep (`_Keep`로 이동) |
| `Delete` | Trash (`_Trash`로 이동) |
| `Ctrl + Z` | 이동 되돌리기 (최대 50회) |
| `B` | Batch 그리드 모드 전환 |
| `P` | Triage 모드 전환 |
| `C` | Compare 모드 전환 |
| `Space` | (Batch/Triage) 현재 이미지 선택/해제 |
| `Q` | 랜덤 이미지 |
| `/` | 검색창 포커스 |
| `R` | 현재 폴더 새로고침 |
| `Ctrl + Alt + D` | Debug Panel 토글 |
