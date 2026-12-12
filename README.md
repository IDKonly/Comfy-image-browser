<div align="center">

# 🖼️ ComfyView

**Rust + GPUI 기반 초고속 네이티브 AI 이미지 브라우저 & 프롬프트 스튜디오**
ComfyUI · Automatic1111 사용자를 위한 데스크톱 큐레이션, 와일드카드 엔지니어링, 모바일 릴스 피드 올인원 도구

<p>
  <strong>한국어</strong> · <a href="./README.en.md">English</a>
</p>

<p>
  <a href="https://github.com/IDKonly/Comfy-image-browser/releases"><img src="https://img.shields.io/github/v/release/IDKonly/Comfy-image-browser?style=flat-square&color=4F46E5" alt="Latest Release" /></a>
  <a href="https://github.com/IDKonly/Comfy-image-browser/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/IDKonly/Comfy-image-browser/ci.yml?style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Rust-GPUI%20Direct3D%2011.1-0D9488?style=flat-square&logo=rust&logoColor=white" alt="Rust GPUI" />
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Linux%20NAS-334155?style=flat-square" alt="Platform" />
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-D97706?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="#-설치-및-실행">다운로드 &amp; 설치</a> ·
  <a href="#-워크플로우-한눈에-보기">워크플로우</a> ·
  <a href="#-핵심-기능">핵심 기능</a> ·
  <a href="#-실측-성능">성능</a> ·
  <a href="#-상세-가이드">상세 가이드</a>
</p>

<br />

<img src="./docs/assets/screenshots/single-view.png" alt="ComfyView Single View — FTS5 Search, GPU ZoomPan Viewport, and Metadata Inspector" width="100%" />

</div>

---

## 왜 ComfyView인가요?

수만 장의 AI 생성 이미지를 브라우저 기반 뷰어로 열면 느린 기동, 높은 메모리 점유, 썸네일 디스크 캐시 폭발에 시달리기 쉽습니다.
**ComfyView**는 WebView와 Node.js를 완전히 걷어낸 **단일 프로세스 Rust + GPUI(Direct3D 11.1) 네이티브 앱**입니다.

- **지연 없는 대용량 탐색**: 현재 보고 있는 이미지를 중심으로 양방향으로 퍼지는 **스프레드 인덱싱** + SQLite `v3` FTS5 + 0-디스크 GPU 텍스처 LRU 캐시.
- **안전한 비파괴 큐레이션**: `_Keep` / `_Trash` 이동, 최대 50단계 `Undo`, 확인 단계를 거치는 `Auto-Classify` · `Move NSFW` · `Move to NAS`.
- **프롬프트 엔지니어링 완결**: 수많은 이미지의 프롬프트를 분석해 와일드카드(`{a|b|c}`)로 압축하고, Tag Taxonomy · Recombiner · 상주 CUDA `AI Composer`로 다음 생성까지 연결합니다.
- **PC에서 모바일로 이어지는 워크플로우**: 내장 **Comfy Reels** 서버와 독립 Linux/Docker **`nas-feed`** 로 휴대폰에서 스와이프 선별 및 ComfyUI 실시간 `LIVE` 추종을 지원합니다.

---

## 🔄 워크플로우 한눈에 보기

생성부터 선별, 와일드카드 추출, 후처리, 다시 ComfyUI 큐 전송까지 하나의 닫힌 피드백 루프로 연결됩니다.

<p align="center">
  <img src="./docs/assets/workflow-diagram.png" alt="The ComfyView Creator Loop — Generate, Curate, Engineer Prompts, Polish and Loop Back" width="100%" />
</p>

---

## ✨ 핵심 기능

### 1. 4대 네이티브 뷰 & 프롬프트 Diff (`Single · Batch · Triage · Compare`)
모드를 전환해도 현재 보고 있는 이미지의 포커스가 유지됩니다. 인스펙터를 숨긴 고속 Masonry 선별(`Triage`), 2-up/4-up 동기화 비교 및 태그 Diff(`Compare`), 커서 앵커 GPU 줌/팬(`Single`)을 한 번의 단축키로 오갑니다.

<table>
  <tr>
    <td width="50%">
      <img src="./docs/assets/screenshots/batch-triage-grid.png" alt="Triage Masonry Grid" />
      <p align="center"><sub><b>Triage (`P`)</b> — 인스펙터를 숨긴 전체 폭 가상 Masonry 고속 선별</sub></p>
    </td>
    <td width="50%">
      <img src="./docs/assets/screenshots/compare-diff.png" alt="Compare 2-up with Prompt Diff" />
      <p align="center"><sub><b>Compare (`C`)</b> — 2-up/4-up 동기화 비교 + 실시간 프롬프트/파라미터 Diff</sub></p>
    </td>
  </tr>
</table>

👉 [보기 모드 · 검색 · Folder Actions · NSFW 필터 · 단축키 전체 가이드](./docs/guides/ko/features-and-shortcuts.md)

---

### 2. Prompt Studio (`Workshop · Tag Taxonomy · Recombiner · AI Composer`)
Rust 단일 SSOT 엔진(`crates/prompt-engine`)으로 프롬프트를 정제·구조화합니다. Jaccard 유사도 클러스터링, Danbooru 사전 규칙(`danbooru.csv`), 폭포수 Tag Taxonomy(`Reach` 계산), 상주 PyTorch CUDA `AI Composer`(유휴 VRAM 자동 언로드 + Win32 Job Object 즉시 취소)까지 내장되어 있습니다.

<p align="center">
  <img src="./docs/assets/screenshots/prompt-studio.png" alt="Prompt Studio Workshop" width="96%" />
</p>

👉 [Prompt Studio 상세 가이드 (Workshop · Taxonomy · Recombiner · AI Composer)](./docs/guides/ko/prompt-studio.md)

---

### 3. Image Tools (`Batch Crop · Converter · Shrink`)
LoRA 학습 데이터셋 준비와 대용량 아카이브 정리를 앱 안에서 바로 끝냅니다. 스마트 스냅 가이드와 `2×2`·`3×3`·`4×4` 그리드·실시간 해상도 배지를 제공하는 **Batch Crop**, 메타데이터를 보존하는 **PNG ↔ WebP Converter**, 워크플로 JSON 정리 및 용량 최적화 **Shrink**를 지원합니다.

<p align="center">
  <img src="./docs/assets/screenshots/image-tools-crop.png" alt="Image Tools Batch Crop Canvas" width="96%" />
</p>

---

### 4. 모바일 Comfy Reels & 독립 NAS 서버 (`nas-feed`)
PC 앞을 벗어나 휴대폰 브라우저(PWA standalone 지원)에서 릴스처럼 위아래로 넘기며 좌우 스와이프로 Keep/Trash를 분류하고, ComfyUI가 생성하는 새 이미지를 SSE 기반 **`LIVE`** 피드로 실시간 감상할 수 있습니다.

<p align="center">
  <img src="./docs/assets/screenshots/mobile-reels.png" alt="Mobile Comfy Reels Browse and Feed UI" width="76%" />
</p>

👉 [모바일 Comfy Reels 전체 가이드 (LIVE · SFW 모드 · 이어하기)](./docs/guides/ko/mobile-reels.md) · [독립 Linux/NAS 서버 (`nas-feed`)](./nas-feed/README.md)

---

## ⚡ 실측 성능

Windows 릴리스 빌드(`--release`) 기준 Phase 2 네이티브 GPUI 실측 핵심 지표입니다. 상세한 측정 환경과 Phase 1(Tauri) 대비 비교 데이터는 [정량 평가 리포트](./docs/quantitative_evaluation_report.md)에서 확인할 수 있습니다.

| 지표 | 실측 결과 | 비고 |
|---|---:|---|
| **콜드 스타트 (창 표시)** | **`263 ms`** | 빈 시작 기준 (1,000장 스캔 포함 시 `696 ms`) |
| **라이브 프로세스 수** | **`1개`** | 단일 `comfyview-gpui.exe` (WebView 자식 프로세스 없음) |
| **메모리 사용량 (RSS)** | **`78.4 MiB`** | 빈 시작 기준 (1,000장 스캔 후 `101.3 MiB`) |
| **콜드 썸네일 처리량** | **`813.9 thumbs/s`** | SIMD 리사이즈 + JPEG DCT 스케일 디코드 |
| **웜 썸네일 캐시 히트 (`p50`)** | **`18.5 ns`** | GPU VRAM `TextureLruCache` 직접 조회 |
| **디스크 썸네일 캐시 쓰기** | **`0 files`** | 임시 `.jpg`/`.part` 파일 생성 완전 제거 |
| **IPC JSON 직렬화 비용** | **`0 B`** | 인프로세스 `Arc` DTO 직접 전달 |
| **10,000장 태그 자동완성 (`cold`)** | **`73.7 ms`** | SQLite `v3` WAL 읽기 풀 + FTS5 trigram |

---

## 📦 설치 및 실행

### 1) 릴리스 바이너리 다운로드 (권장)

[GitHub Releases](https://github.com/IDKonly/Comfy-image-browser/releases)에서 환경에 맞는 배포판을 내려받으세요.

| 배포판 | 대상 환경 | 특징 |
|---|---|---|
| **`ComfyView-Setup.exe`** *(권장)* | Windows x64 | 표준 인스톨러. 가볍게 설치한 뒤 필요 시 앱 내에서 SHA-256 검증 **AI Composer 팩(Base / CPU / CUDA)** 을 원클릭 다운로드 |
| **`ComfyView-Full-Offline-Setup.exe`** (+ `.bin`) | Windows x64 (오프라인) | CUDA 런타임과 AI Composer 베이스 스위트가 모두 포함된 완전 오프라인 풀 번들 인스톨러 |
| **`comfyview-gpui-windows-x64.zip`** | Windows x64 (포터블) | 설치 없이 압축 해제 후 `comfyview-gpui.exe` 바로 실행 |
| **`nas-feed-linux-x64.tar.gz`** | Linux / NAS / Docker | 데스크톱 없이 24시간 Comfy Reels 모바일 피드를 제공하는 독립 서버 ([설정 가이드](./nas-feed/README.md)) |

### 2) 소스에서 빌드 · 실행

사전 준비: [Rust (`rustup`)](https://rustup.rs/) (순수 Rust + Python 저장소로 Node.js는 필요하지 않습니다. GPU `AI Composer`를 소스에서 직접 쓸 때만 Python 3.10+ 및 PyTorch CUDA 필요.)

```powershell
# GPUI 네이티브 릴리스 실행 (또는 루트의 run.bat 실행)
cargo run --release -p comfyview-gpui --locked

# GPUI 릴리스 바이너리 빌드 (또는 build.bat 실행)
cargo build --release -p comfyview-gpui --locked
```

### 3) 헤드리스 CLI & 검증

`comfyview-gpui.exe [<folder_path>]`로 특정 폴더를 바로 열거나, `auto-classify`, `move-nsfw`, `batch-crop`, `convert`, `shrink`, `lexicon` 서브커맨드(`--help` 참고)를 자동화 스크립트에서 헤드리스로 실행할 수 있습니다.

---

## 🚀 빠른 시작

1. **폴더 열기**: 헤더 좌측 **Open Folder**로 이미지 폴더를 엽니다(하위 폴더 포함은 **Recursive** 토글).
2. **고속 선별**: `←`/`→`로 넘기며 `K`로 보관(`_Keep`), `Delete`로 휴지통(`_Trash`) 이동. 실수하면 `Ctrl+Z`.
3. **뷰 전환**: 대량 정리는 `B`(Batch) / `P`(Triage), 프롬프트·이미지 비교는 `C`(Compare).
4. **확장 워크플로우**: 헤더의 **Prompt Studio**로 와일드카드·프롬프트를 추출하거나, ⚙️ **Settings → Mobile & NSFW**에서 서버를 켜 휴대폰으로 이어서 분류합니다.

---

## 🏗️ 아키텍처 개요

데스크톱 GPUI 앱과 독립 Linux/NAS 서버가 동일한 Rust 도메인 크레이트를 공유하며, GPU 연산이 필요한 `AI Composer`만 격리된 상주 PyTorch 워커로 분리되어 있습니다.

<p align="center">
  <img src="./docs/assets/architecture-diagram.png" alt="ComfyView Pure Rust Native Architecture + Resident CUDA Worker" width="100%" />
</p>

| 계층 | 구성 요소 |
|---|---|
| **Desktop UI** | `apps/comfyview-gpui` — Rust, GPUI (`gpui-kit 0.11.0`, Direct3D 11.1), `smol`+`tokio` 브리지 |
| **Core & Prompt Engine** | `crates/comfy-core` (스캐너/메타데이터/SIMD+DCT 썸네일/파일연산/NAS/키체인), `crates/prompt-engine` (와일드카드/Taxonomy/Recombiner/ComfyUI HTTP/ML 브리지) |
| **Mobile & NAS** | `crates/mobile-core` + `nas-feed` (Axum HTTP + SSE 라이브 피드 + 독립 Linux 바이너리) |
| **Database & ML** | SQLite `v3` WAL + FTS5 trigram (`.image_manager_v3.db`), `tools/v3/ml_worker.py` (PyTorch CUDA JSON-RPC 2.0) |

---

## 📚 상세 가이드

- [기능 상세 · Image Tools · 설정 · 단축키](./docs/guides/ko/features-and-shortcuts.md)
- [Prompt Studio 가이드 (Workshop · Tag Taxonomy · Recombiner · AI Composer)](./docs/guides/ko/prompt-studio.md)
- [모바일 가이드 (Comfy Reels · LIVE · SFW 모드)](./docs/guides/ko/mobile-reels.md)
- [독립 NAS 피드 서버 (`nas-feed`)](./nas-feed/README.md)
- [아키텍처 문서](./docs/architecture.md) · [정량 성능 평가 리포트](./docs/quantitative_evaluation_report.md)

---

## ⚠️ Notice & Limitations

> [!WARNING]
> - 이 프로젝트의 코드는 AI 보조 워크플로와 제작자의 아키텍처 설계를 결합해 작성·검증되었습니다.
> - 의도치 않은 취약점이 있을 수 있으며 사용에 따른 책임은 사용자에게 있습니다. 제보된 이슈는 비정기적으로 유지보수됩니다.
> - 메타데이터(프롬프트 등) 추출은 제작자의 ComfyUI / Automatic1111 워크플로에 맞춰 설계되어, 모든 커스텀 노드·워크플로에서의 동작을 보장하지는 않습니다.

## 📄 License

이 프로젝트는 [MIT License](./LICENSE) 하에 배포됩니다.
