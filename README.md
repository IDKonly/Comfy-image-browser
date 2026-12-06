# 🖼️ ComfyView

**Rust + GPUI 기반 고성능 네이티브 AI 이미지 브라우저 & 프롬프트 스튜디오 — ComfyUI / A1111 사용자를 위한 데스크톱 도구**

ComfyView는 수만 장의 생성 이미지를 지연 없이 탐색·검색·정리하고, 프롬프트 메타데이터를 분석해 나만의 **와일드카드**로 압축·재조합하도록 설계된 **Rust + GPUI 네이티브 데스크톱 앱**([apps/comfyview-gpui](./apps/comfyview-gpui))입니다. PC에서 정리하다가 휴대폰으로 이어서 분류할 수 있는 **모바일 피드(Comfy Reels)** 와 독립 NAS 서버([nas-feed](./nas-feed))도 내장되어 있습니다.

> ⚠️ **고지**
> - 이 프로젝트의 코드는 AI 보조 워크플로와 제작자의 아키텍처 설계를 결합해 작성·검증되었습니다.
> - 의도치 않은 취약점이 있을 수 있으며 그 책임은 사용자에게 있습니다. 제보된 취약점은 비정기적으로 유지보수됩니다.
> - 메타데이터(프롬프트 등) 추출은 제작자의 ComfyUI / A1111 워크플로에 맞춰 설계되어, 다른 커스텀 워크플로에서의 동작은 보장하지 않습니다.

---

## 목차

- [설치 및 실행](#-설치-및-실행)
- [빠른 시작](#-빠른-시작)
- [화면 구성](#-화면-구성)
- [보기 모드 (Single · Batch · Triage · Compare)](#-보기-모드-single--batch--triage--compare)
- [탐색 · 인덱싱 · 실시간 갱신](#-탐색--인덱싱--실시간-갱신)
- [검색 · 유사도 검색](#-검색--유사도-검색)
- [파일 분류 · Folder Actions (Keep / Trash / Undo / 이동)](#-파일-분류--folder-actions-keep--trash--undo--이동)
- [NSFW 분류](#-nsfw-분류)
- [이미지 우클릭 메뉴](#-이미지-우클릭-메뉴)
- [Prompt Studio (Workshop · Tag Taxonomy · Recombiner · AI Composer)](#-prompt-studio-workshop--tag-taxonomy--recombiner--ai-composer)
- [Image Tools (Batch Crop · Converter · Shrink)](#-image-tools-batch-crop--converter--shrink)
- [설정](#-설정)
- [키보드 단축키](#-키보드-단축키)
- [모바일 가이드 (Comfy Reels)](#-모바일-가이드-comfy-reels)
- [기술 스택](#-기술-스택)

---

## 📦 설치 및 실행

### 1) 릴리스 바이너리 다운로드 (권장)
- **Windows 데스크톱 앱**: [GitHub Releases](https://github.com/IDKonly/Comfy-image-browser/releases)에서 `comfyview-gpui-windows-x64.zip`을 내려받아 압축을 푼 뒤 `comfyview-gpui.exe`를 실행합니다(`tools/v3` 및 `AI Composer` 보조 스크립트 포함).
- **Linux / NAS 독립 피드 서버**: `nas-feed-linux-x64.tar.gz`를 내려받거나 Docker 이미지를 빌드해 실행합니다(상세 설정은 [nas-feed/README.md](./nas-feed/README.md) 참고).

### 2) 소스에서 빌드 · 실행
**사전 준비:** [Rust (`rustup`)](https://rustup.rs/) 가 설치되어 있어야 합니다. (순수 Rust + Python 네이티브 저장소로 Node.js는 필요하지 않습니다.)
- **선택 사항 (AI Composer):** GPU 기반 프롬프트 생성/재학습(`AI Composer`)을 사용하려면 Python 3.10+ 및 PyTorch CUDA 환경(`tools/v3/ml_worker.py`)이 필요합니다.

| 작업 | Windows 스크립트 | 직접 실행 |
|---|---|---|
| GPUI 네이티브 실행 | 루트의 `run.bat` 실행 | `cargo run --release -p comfyview-gpui --locked` |
| GPUI 릴리스 빌드 | `build.bat` 실행 | `cargo build --release -p comfyview-gpui --locked` |

`run.bat`과 `build.bat`은 GPUI 네이티브 바이너리(`comfyview-gpui.exe`)를 직접 실행·빌드합니다. 첫 실행 시 Rust 릴리스 컴파일로 수 분이 걸릴 수 있습니다.
- **헤드리스 CLI & 검증**: `comfyview-gpui.exe [<folder_path>]`로 특정 폴더를 바로 열거나 `auto-classify`, `move-nsfw`, `batch-crop`, `convert`, `shrink`, `lexicon`(`--help` 참고) 헤드리스 서브커맨드를 실행할 수 있습니다. 통합 검증은 `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify.ps1`로 수행합니다.

---

## 🚀 빠른 시작

1. **Open Folder**(헤더 좌측)로 이미지 폴더를 엽니다. 하위 폴더까지 보려면 **Recursive**를 켭니다.
2. 폴더를 처음 열면 백그라운드에서 메타데이터 인덱싱(`.image_manager_v3.db`)이 시작됩니다(진행 상황은 헤더/푸터에 표시).
3. `←`/`→`로 이미지를 넘기고, `K`로 보관(`_Keep`), `Delete`로 휴지통(`_Trash`)으로 분류합니다. 실수하면 `Ctrl+Z`.
4. 대량 정리는 `B`(Batch) 또는 인스펙터 없는 고속 선별 뷰 `P`(Triage)에서 처리하고, 프롬프트/이미지 비교는 `C`(Compare)에서 확인합니다.
5. **Prompt Studio**(Workshop · Tag Taxonomy · Recombiner · AI Composer)로 와일드카드·프롬프트를 만들거나, **Settings → Mobile & NSFW**를 켜고 휴대폰으로 이어서 분류합니다.

---

## 🧭 화면 구성

- **헤더(상단)**: Open Folder / 최근 폴더 드롭다운 / LRI·PDI Bidi 안전 경로 브레드크럼 / Recursive 토글 / 4대 보기 모드 탭(`Single · Batch · Triage · Compare`) / **Prompt Studio** / **Image Tools** / **Folder Actions** 확인 메뉴(`Auto-Classify`, `Move NSFW`, `Move to NAS`) / Debug(`Ctrl+Alt+D`) / 설정(⚙️).
- **사이드바(좌측)**: FTS5 고급 검색창, 필터(모델·샘플러), 태그 자동완성. 폭 조절 가능.
- **메인 뷰(중앙)**: 현재 이미지(GPU `ZoomPan`), 10k+ 가상 Masonry 그리드, 또는 2-up/4-up Compare 패널.
- **인스펙터(우측)**: 현재 이미지의 프롬프트·네거티브·모델·샘플러·시드 등 메타데이터, 유사도 검색(`Triage` 및 `Compare`에서는 공간 확보를 위해 자동 숨김).
- **푸터(하단)**: 현재 위치, 총 장수, 인덱싱 진행률.

---

## 🖥️ 보기 모드 (Single · Batch · Triage · Compare)

헤더의 4대 평탄화 탭 또는 단축키로 전환합니다. 모드를 바꿔도 현재 이미지에 대한 포커스는 유지됩니다.

- **Single** — 한 장을 크게 보며 메타데이터를 확인. 커서 앵커 GPU 줌/팬 지원.
- **Batch (`B`)** — 가상 스크롤 썸네일 그리드. `Space`로 다중 선택 후 일괄 Keep/Trash/이동. 수천 장을 리드미컬하게 정리할 때 사용.
- **Triage (`P`)** — 구 `Peaking` 모드를 개선한 고속 선별 뷰. 우측 인스펙터를 숨기고 넓은 가상 Masonry 그리드와 고속 Keep/Trash 단축키/타일 퀵 액션으로 메타데이터 방해 없이 빠르게 선별합니다.
- **Compare (`C`)** — 2-up / 4-up(`A`·`B`·`C`·`D`) 동기화 비교 뷰 및 프롬프트/워크플로 Diff 패널(`CompareDiffPanel`). 중복되는 우측 인스펙터를 자동으로 숨기며, `Compare Follow`로 현재 탐색 이미지에 맞춰 유사 이미지를 즉시 페어링합니다.

---

## 📂 탐색 · 인덱싱 · 실시간 갱신

- **멀티스레드 스캐닝**: Rust `Rayon`으로 이미지와 메타데이터를 병렬 인덱싱하고 `SQLite`에 저장합니다.
- **스프레드 인덱싱**: 수만 장 폴더를 열어도 앱이 멈추지 않습니다. **현재 보고 있는 이미지를 기준으로 양방향으로 퍼져나가며** 가까운 이미지부터 우선 인덱싱합니다.
- **실시간 청크 동기화**: 50장 단위로 즉시 DB에 반영되어, 인덱싱 중에도 프롬프트·검색 결과가 점진적으로 채워집니다.
- **폴더 실시간 감시**: 보고 있는 폴더에 파일이 추가/삭제되면 목록이 자동 갱신됩니다(현재 Recursive/정렬 설정을 따름).
- **최근 폴더**: Open Folder 옆 드롭다운에서 최근 연 폴더로 빠르게 이동합니다.

---

## 🔎 검색 · 유사도 검색

- **고급 검색**(사이드바): 프롬프트 키워드 + 모델/샘플러 필터를 조합해 즉시 검색. `/`로 검색창에 포커스. **인증 폴더 전체 검색** 옵션을 켜면 현재 폴더를 넘어 등록된 인증 폴더까지 검색합니다.
- **유사도 검색**(인스펙터): 현재 이미지의 태그를 기준으로 비슷한 이미지를 찾습니다. 비교할 태그 개수를 조절할 수 있습니다.
- 검색 결과 보기 중 폴더가 갱신되어도 검색 상태는 유지됩니다.

---

## 🗂️ 파일 분류 · Folder Actions (Keep / Trash / Undo / 이동)

비파괴적 분류 — 영구 삭제 대신 폴더로 이동시키므로 언제든 복구할 수 있습니다.

- **Keep (`K`)**: 원본 경로 하위 `_Keep` 폴더로 이동.
- **Trash (`Delete`)**: `_Trash`로 이동. `_Trash` 안에서 다시 Trash하면 확인 후 영구 삭제됩니다.
- **Undo (`Ctrl+Z`)**: 최근 이동 작업을 되돌립니다(최대 50회, `MoveBatchResult`로 부분 실패 시에도 정확한 항목만 복원).
- **폴더로 이동 / 검색 결과 이동**: 선택 또는 검색 결과 전체를 지정한 이름의 하위 폴더로 이동.
- **Folder Actions 확인 메뉴** (헤더 드롭다운 — 오클릭 방지를 위해 미리보기·확인 단계 제공):
  - **Auto-Classify**: 현재 폴더의 하위 폴더 이름과 이미지의 **파일명 또는 프롬프트**가 일치하면 미리보기 확인 후 해당 하위 폴더로 이동합니다. (`_Trash`/`_Keep` 내부 파일은 재귀 시에도 자동 제외됩니다.)
  - **Move NSFW**: 설정된 NSFW 키워드 매칭 이미지를 확인 후 `nsfw` 하위 폴더로 이동합니다.
  - **Move to NAS**: 선택한 이미지 또는 현재 이미지를 연결된 `nas-feed` 서버로 업로드·이동합니다.

---

## 🔞 NSFW 분류

특정 NSFW 태그가 포함된 이미지를 한 번에 `nsfw` 하위 폴더로 모읍니다.

- 헤더의 **Folder Actions → Move NSFW** → 현재 폴더(Recursive면 하위까지, `_Trash`/`_Keep` 제외)를 스캔해, **양성 프롬프트 또는 파일명**이 설정된 NSFW 키워드와 매칭되는 이미지 개수를 미리 확인한 뒤 `nsfw` 폴더로 이동합니다.
- 매칭은 **단어 경계 + 복수형** 기준입니다: `sex`는 `sex`/`sexes`에 매칭되지만 `sexy`/`unisex`에는 매칭되지 않고, `nipple`은 `nipples`도 잡습니다. **네거티브 프롬프트는 의도적으로 제외**합니다(네거티브에 넣은 `nude`는 오히려 SFW를 의미하므로).
- 어떤 태그를 NSFW로 볼지는 **Settings → Mobile & NSFW (Content Filter)** 에서 자유롭게 편집합니다. 이 목록은 모바일 **SFW 모드**와도 공유됩니다.

---

## 🖱️ 이미지 우클릭 메뉴

이미지를 우클릭하면:

- **Open file location** — 파일 탐색기에서 해당 위치를 엽니다.
- **Add to Compare** — Compare 뷰 슬롯(`A`·`B`·`C`·`D`)에 즉시 배치합니다.
- **Copy image** — 이미지를 OS 클립보드에 복사합니다(다른 앱에 `Ctrl+V`로 붙여넣기).
- **Move to NAS…** — 선택한 이미지(또는 우클릭한 이미지)를 연결된 `nas-feed` 서버로 업로드·이동합니다.
- **Copy file path** — 파일 경로를 클립보드에 복사합니다.
- **Keep / Trash (또는 Delete Permanently…)** — 즉시 `_Keep`·`_Trash`로 분류하거나 `_Trash` 내부에서 확인 후 영구 삭제합니다.
- **Find Similar (5)** — 현재 이미지의 상위 5개 태그를 기준으로 유사 이미지를 즉시 검색합니다.

---

## 🪄 Prompt Studio (Workshop · Tag Taxonomy · Recombiner · AI Composer)

헤더의 **Prompt Studio** 오버레이에서 프롬프트 분석·정제·분류·재조합·AI 생성을 통합 제공합니다.

### 1) Workshop (와일드카드 & 배치 모드)
수많은 이미지의 프롬프트를 분석해 최적화된 와일드카드 소스(`{tagA|tagB|tagC}`)를 생성하고, 구 `Pipeline` 기능을 흡수한 **Batch 모드**로 그룹별 `.txt` 파일까지 일괄 출력합니다.

- **Jaccard 유사도 분석**: 프롬프트 간 거리를 계산해 비슷한 결과물을 지능적으로 그룹화합니다.
- **병합 모드**: **Simple Mode**(빈도 높은 공통 태그 추출 + 선택지 결합), **Mix Mode**(재귀적 계층 와일드카드 생성), **Universal Base**, **Preserve Order 모드**, **Cleaning Base (공통 태그 빼기)** 지원.
- **태그 정제 필터 (`TagRefiner`)**: 단어 수 제한, 포함/제외 필터, 중복 제거, `AUTO:PARTIAL` / `AUTO:LENGTH` / `EXCEPTION` 배지 일치(Rust `prompt-engine` 단일 SSOT).
- **태그 사전 규칙(Tag Rules)**: [tagcomplete](https://github.com/DominikDoom/a1111-sd-webui-tagcomplete) `danbooru.csv` 기반 `Drop kind`, `Attributes`, `Min posts`, `Vary instead of drop(패싯)`, `Prune covered entries` 지원 (`Exceptions → exact/partial/단어 수 → 패싯 추상화 → 사전 규칙` 우선순위).
- **확장(Expansion) 미리보기 & Batch 내보내기**: `run_workshop_batch` 단일 Rust 경로로 `<날짜>_<카테고리>_<그룹>.txt` 출력, `All / SFW / NSFW / Split` 분리, **Scene Registers** 기반 장면별 출력 지원.

> 참고: 프롬프트를 태그로 분해할 때 `<lora:...>` 같은 LoRA/임베딩 토큰은 쉼표가 없어 실제 태그에 붙어 있어도 별도 토큰으로 분리되므로, 마지막 태그가 LoRA와 함께 통째로 제거되는 문제가 없습니다.

### 2) Tag Taxonomy (구 Tag Classifier)
프롬프트의 **태그 자체를 분류·정규화**하는 워크스테이션입니다(폴더 이동이 아니라 텍스트 가공).

- **헤더**: 프리셋 선택 · 저장 · 삭제 · JSON 설정 가져오기/내보내기 · 출력 패널 접기.
- **왼쪽 레일(탭)**: **Groups(Subset)** (폭포수 우선순위 `↑ ↓`), **Vars(Word Group)** (`{이름}` 병합/정규화), **Regs(Scene Registers)** (장면 단위 분류 축).
- **가운데(작업 영역)**: `Editor` / `Source` / `Library` 전환, 줄 이동·삽입·삭제, 폴더/워크숍 가져오기, `Compile`. `Aa − 10px +` 스테퍼로 태그 칩 글자 크기 조절.
- **주요 기능**: **Flow Result** 실시간 미리보기, **Library** (`Reach` 정렬 + `compute_reach` Rust 계산 + 상위 그룹 선점 표시), `Editor / Source` 가상화 대량 편집, 프리셋 저장.

### 3) Recombiner
분류된 프롬프트 그룹과 Scene Register, 추가 규칙(`enabledExtraRules`), `minTagCount` 임계치를 조합해 정제된 프롬프트 세트를 재조합·내보냅니다.

### 4) AI Composer (상주 PyTorch JSON-RPC 워커)
`tools/v3/ml_worker.py` 상주 JSON-RPC 2.0 CUDA 워커를 통해 LoRA 프롬프트 생성(`lora_produce`), 재학습(`lora_retrain`), 롤백, ComfyUI 전송을 실행합니다.
- **유휴 VRAM 자동 언로드**: 지정된 유휴 시간 후 GPU VRAM을 자동으로 해제(`unload_vram`).
- **즉시 취소 (Win32 Job Object)**: 실행 중 취소 시 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`로 하위 `python.exe` 프로세스를 잔존 없이 즉시 종료합니다.

---

## ✂️ Image Tools (Batch Crop · Converter · Shrink)

헤더의 **Image Tools** 오버레이에서 이미지 후처리 도구를 실행합니다.

- **Batch Crop**: LoRA 학습·썸네일용 다중 크롭 캔버스. 스마트 스냅 가이드, 다중 영역 동시 이동/리사이즈, 1:1·16:9 비율 프리셋, 2x2·3x3 그리드 생성, 3분할 가이드라인 및 실시간 해상도(WxH), `ChooseColor` 배경색 지정.
  - **단축키**: `Mouse Drag`(영역 생성), `Shift+Drag`(축/비율 고정), `Alt+Drag`(스냅 무시), `Ctrl+C/V`(크기 복사·붙여넣기), `Delete/Backspace`(영역 삭제).
- **Converter**: PNG ↔ WebP(손실 품질/무손실) 일괄 변환 및 메타데이터/EXIF 보존.
- **Shrink**: 대용량 PNG/이미지의 용량 최적화 및 ComfyUI 워크플로 JSON 정리.

---

## ⚙️ 설정

헤더의 ⚙️ 아이콘에서 3개 탭으로 구성됩니다(`app_data_dir()/settings.json` 단일 저장 + OS 키체인 비밀 관리):

- **General & Shortcuts** — Library Folders(인증 폴더 등록/재인덱싱), Image Cache Range, Metadata Reading, Keyboard Shortcuts(한글 IME `'Process'` 방어 포함), Database Management(전체 DB 초기화/재구축).
- **Mobile & NSFW** — Mobile Connectivity(서버 활성화, 포트, 이 PC로 제한, 접속 URL, 인증 폴더 공유) 및 Content Filter (NSFW) 키워드 편집.
- **NAS Server** — `nas-feed` 서버 URL(`http://`·`https://` 검증), 비밀번호(OS 키체인 저장), 연결 테스트.

---

## ⌨️ 키보드 단축키

기본 단축키(General & Shortcuts 탭에서 커스텀 가능; 모달/입력창/IME 조합 중 자동 차단):

| 키 | 동작 |
|---|---|
| `→` / `←` | 다음 / 이전 이미지 |
| `K` | Keep(`_Keep`로 이동) |
| `Delete` | Trash(`_Trash`로 이동) |
| `Ctrl + Z` | 이동 되돌리기(최대 50회) |
| `B` | Batch 그리드 모드 전환 |
| `P` | Triage 모드 전환 |
| `C` | Compare 모드 전환 |
| `Space` | (Batch/Triage) 현재 이미지 선택/해제 |
| `Q` | 랜덤 이미지 |
| `/` | 검색창 포커스 |
| `R` | 현재 폴더 새로고침 |
| `Ctrl + Alt + D` | Debug Panel 토글 |

배치 크롭 단축키는 위 [Image Tools](#-image-tools-batch-crop--converter--shrink) 섹션을 참고하세요.

---

## 📱 모바일 가이드 (Comfy Reels)

PC 앞이 아니어도 휴대폰으로 대량 이미지를 빠르게 감상·분류하고, ComfyUI 생성 결과를 실시간으로 볼 수 있습니다.

### 1) 서버 켜기 & 접속
1. ⚙️ **Settings → Mobile Connectivity** 에서 **Enable Server** 활성화.
2. **Restrict to this PC**(이 PC로 제한)가 **꺼져** 있어야 휴대폰에서 접속됩니다.
3. 표시되는 **Access URL**(`http://192.168.x.x:4882`)을 휴대폰 브라우저에 입력.

### 2) 인증 폴더 (Authorized Folders)
- 설정의 **Authorized Folders** 옆 `+`로 자주 쓰는 루트 폴더를 등록하면, 데스크톱에서 열어주지 않아도 휴대폰에서 그 폴더와 하위를 항상 탐색할 수 있습니다(등록 시 백그라운드 인덱싱).

### 3) 피드 조작
- **상하 스크롤**: 릴스 스타일로 한 장씩 스냅되며 넘김.
- **분류**: 좌우 **스와이프**(왼쪽 🗑️ Trash / 오른쪽 ⭐ Keep) 또는 우측 액션 버튼(**Keep / Skip / Trash**). 분류 직후 잠시 **Undo** 가능.
- **Skip(보류)**: 그냥 다음으로 넘기면 보류 처리.
- **더블탭/핀치 줌**: 이미지를 자세히 보기.
- **위로 스크롤로 이전 이미지 보기**: 특정 위치에서 시작(Resume)해도, 위로 스크롤하면 그 이전 이미지까지 모두 볼 수 있습니다.
- **정렬(Order)**: 폴더 화면에서 **이름** / **생성 시간** 선택. 둘 다 오름차순이라 새로 생성된 이미지는 항상 피드 끝에 붙습니다.
- **이어하기 / 점프**: 폴더별 마지막 위치를 **파일 경로 기준**으로 저장하므로, 그동안 앞쪽 이미지를 정리해 번호가 밀려도 보던 그 이미지에서 이어집니다(그 파일이 사라졌으면 근처에서 시작). 헤더 중앙 인덱스를 터치하면 번호 점프 + **Latest**(맨 끝으로).
- **Side**: 헤더 **SIDE** 버튼으로 분류 버튼 위치(좌/우) 전환.
- **대용량 폴더**: 폴더 목록을 통째로 받지 않고 스크롤에 맞춰 나눠 받습니다. 다음 묶음은 **번호가 아니라 마지막으로 받은 이미지를 기준**으로 요청하므로, 그 사이에 Keep/Trash로 몇 장을 정리해 폴더가 줄어도 그만큼 건너뛰는 일이 없습니다. 화면 앞뒤 몇 장만 원본을 들고 있어 수천 장 폴더를 오래 넘겨도 탭이 무거워지지 않습니다.

### 4) 피드 끝에서 새로고침
- 피드 끝에는 **새로고침 카드**가 있습니다. 카드에서 **위로 쭉 당기거나**(놓으면 실행) 카드의 **↻ Check for new images** 를 눌러 폴더를 다시 확인합니다.
- 새 이미지가 있으면 이어 붙이고 **그 첫 장으로 이동**하며, 없으면 "No new images"로 알려줍니다. 끝에 도달하면 자동으로도 한 번 확인합니다.
- 아직 폴더를 다 못 받은 상태라면 같은 동작이 "다음 묶음 불러오기"로 작동합니다.

### 5) LIVE (실시간 생성 피드)
- 헤더 **LIVE**는 켜고 끄는 스위치이자 **목적지**입니다. 어디에 있든 누르면 **폴더가 실제로 자라고 있는 지점 — 가장 최신 이미지 — 로 이동하고** 이후 새 이미지를 따라갑니다. 이미 그 자리에 있을 때만 끄기 버튼으로 동작합니다(그때는 "이동"이 아무 일도 하지 않으므로).

  | 상태 | 표시 | 누르면 |
  |---|---|---|
  | 꺼짐 / 브라우즈 화면 | `LIVE` | 추종 시작 + 최신 이미지로 이동(브라우즈에서는 피드로 진입) |
  | 켜짐, 뒤쪽을 보는 중 | `LIVE ↓12` (앰버) | 최신 이미지로 이동(앞에 12장 있다는 뜻) |
  | 켜짐, 최신을 보는 중 | `● LIVE` (빨강) | 추종 중지 |

  뒤로 스크롤하면 버튼이 **"몇 장 뒤처져 있는지" 실시간 표시기**가 되므로, 예전에는 알 수 없던 "새 게 얼마나 쌓였나"를 헤더에서 바로 볼 수 있습니다. 가까이(25장 이내) 있으면 현재 세션을 유지한 채 스크롤하고, 멀거나 아직 끝까지 못 받았으면 끝 지점에서 세션을 다시 열어 중간을 전부 렌더링하지 않습니다.
- 새 이미지는 피드 끝에 즉시 붙고, **최신을 보고 있을 때는 포커스가 새 이미지로 따라갑니다**. 뒤로 스크롤해 예전 이미지를 보는 중이면 가로채지 않습니다.
- ComfyUI 출력 폴더가 바뀌면 휴대폰에서 그 폴더로 이동만 하면 됩니다 — 피드가 현재 폴더를 따라 감시합니다.
- 폴더별로 감시가 따로 붙으므로 **여러 기기가 서로 다른 폴더를 동시에** LIVE로 볼 수 있습니다.
- 감시 대상 폴더 경로 자체에 `_`/`.` 로 시작하는 폴더가 있어도(예: `D:\AI\_comfy\output`) 정상 동작합니다. 폴더 **안쪽**의 `_Trash`/`_Keep`/숨김 폴더만 제외합니다.

### 6) SFW 모드
- 헤더 **SFW** 토글을 켜면 설정의 NSFW 키워드에 해당하는 이미지를 피드에서 숨깁니다. **LIVE로 들어오는 새 이미지도 같은 기준으로 걸러집니다**(새 파일은 인덱스에 없으므로 파일에서 프롬프트를 직접 읽어 판정).
- 판정에 필요한 프롬프트를 읽을 수 없는 이미지는 **숨기는 쪽**으로 처리하고, 폴더 화면에 "N hidden as unjudged"로 몇 장인지 알려줍니다. 이 숫자가 크면 **Settings → Database Management** 에서 그 폴더를 인덱싱하세요.
- SFW를 피드 도중에 켜고 끄면 목록 자체가 바뀌므로, 보고 있던 이미지를 기준으로 피드를 다시 구성합니다.

### 7) 뒤로가기 · 새로고침 · 주소
- 주소(`#/browse?p=…`, `#/feed?p=…`)가 현재 화면을 담고 있어, **뒤로가기**는 피드 → 폴더 → 상위 폴더 → 루트 순으로 움직이고(사이트를 벗어나지 않습니다), **새로고침**하면 보던 화면으로 그대로 돌아옵니다. 폴더 주소를 북마크해 두면 바로 그 폴더로 들어갑니다.
- 확대 보기와 번호 점프 창은 **뒤로가기로 닫힙니다**(피드가 닫히지 않음).

### 8) 주소표시줄 숨기기
- **홈 화면에 추가**해 실행하면 브라우저 주소표시줄 없이 standalone으로 열립니다(안드로이드/iOS 공통). 첫 화면 상단의 안내에서 바로 확인할 수 있고, 닫으면 다시 표시되지 않습니다.

---

## 🛠️ 기술 스택

- **Native Desktop UI**: Rust, GPUI (`gpui-kit 0.11.0`, Direct3D 11.1 `RenderImage` GPU 텍스처 파이프라인)
- **Workspace Core & Services**: `crates/comfy-core` (스캐너/메타데이터/썸네일/파일연산/NAS), `crates/prompt-engine` (와일드카드·재조합·Taxonomy·ComfyUI HTTP·ML 브리지), `crates/mobile-core` + `nas-feed` (Axum 모바일 서버 + SSE 라이브 피드), `notify` (폴더 감시)
- **Database**: SQLite `v3` (`.image_manager_v3.db`, `rusqlite` bundled, `image_raw` 분리, `image_tags`, FTS5 trigram `image_fts`, `DbState::read` WAL 읽기 풀)
- **Concurrency & Media**: `Rayon`, `Walkdir`, `fast_image_resize` (SIMD), JPEG DCT 스케일 디코드, `tokio` + `smol` 런타임 브리지
- **AI Composer ML Worker**: `tools/v3/ml_worker.py` (PyTorch CUDA 상주 JSON-RPC 2.0 데몬, 유휴 VRAM 언로드, Win32 Job Object 즉시 취소)
- **Settings & Secrets**: 통합 `settings.json` 원자적 저장 + OS 키체인(`keyring`)

---

**ComfyView**로 더 빠르고 쾌적한 AI 아트 워크플로를 경험해보세요. 🎨
