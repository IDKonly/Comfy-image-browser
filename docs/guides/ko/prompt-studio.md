# Prompt Studio 가이드

[← README로 돌아가기](../../../README.md) · [English Version](../en/prompt-studio.md)

헤더의 **Prompt Studio** 오버레이는 프롬프트 분석·정제·분류·재조합·AI 생성을 하나의 워크플로로 통합 제공합니다. 모든 핵심 규칙과 연산은 Rust `crates/prompt-engine` 단일 SSOT(Single Source of Truth)로 동작합니다.

---

## 1. Workshop (와일드카드 & 배치 모드)

수많은 이미지의 프롬프트를 분석해 최적화된 와일드카드(`{tagA|tagB|tagC}`)를 생성하고, **Batch 모드**로 그룹별 `.txt` 파일까지 일괄 출력합니다.

- **입력 소스**: `Viewer`(현재 폴더 이미지 즉시 가져오기), `+ Files`, `+ Folder`, 또는 직접 텍스트 입력(`Text`) 지원.
- **Jaccard 유사도 분석**: 프롬프트 간 태그 거리를 계산해 비슷한 결과물을 자동으로 클러스터링합니다.
- **병합 모드**:
  - **Simple Mode**: 빈도 높은 공통 태그를 추출하고 차이 태그를 선택지로 결합.
  - **Mix Mode**: 재귀적 계층 와일드카드 생성.
  - **Tag Order / Preserve Order**: 원본 태그 순서를 보존하며 병합.
  - **Cleaning Base**: 기준 이미지 또는 지정한 베이스 태그(`masterpiece, best quality...`)를 모든 결과에서 일괄 차감.
- **태그 정제 필터 (`TagRefiner`)**: 단어 수 제한(`Max words`), 최소 태그 수(`Min tags`), 포함/제외 필터, 중복 제거, `AUTO:PARTIAL` / `AUTO:LENGTH` / `EXCEPTION` 배지 일치.
- **Danbooru 태그 사전 규칙 (Tag Rules)**: [tagcomplete](https://github.com/DominikDoom/a1111-sd-webui-tagcomplete) `danbooru.csv` 기반 `Drop kind`, `Attributes`, `Min posts`, `Vary instead of drop`(패싯 추상화), `Prune covered entries` 지원.
  - 적용 우선순위: `Exceptions → exact/partial/단어 수 → 패싯 추상화 → 사전 규칙`
- **확장 미리보기 & Batch 내보내기**: `run_workshop_batch` 단일 Rust 경로로 `<날짜>_<카테고리>_<그룹>.txt`를 출력하며 `All / SFW / NSFW / Split` 분리 및 **Scene Registers** 기반 장면별 출력을 지원합니다.

> [!TIP]
> 프롬프트를 태그로 분해할 때 `<lora:...>` 같은 LoRA/임베딩 토큰은 쉼표 없이 태그에 붙어 있어도 별도 토큰으로 분리되므로, 마지막 태그가 LoRA와 함께 통째로 제거되는 문제가 발생하지 않습니다.

---

## 2. Tag Taxonomy (구 Tag Classifier)

파일 이동이 아니라 **프롬프트의 태그 텍스트 자체를 분류·정규화**하는 워크스테이션입니다.

- **헤더**: 프리셋 선택 · 저장 · 삭제 · JSON 설정 가져오기/내보내기 · 출력 패널 접기.
- **왼쪽 레일 (3개 축)**:
  - **Groups (Subset)**: 폭포수 우선순위(`↑ ↓`)로 태그를 그룹에 배정.
  - **Vars (Word Group)**: `{이름}` 변수로 유사 표현을 병합·정규화.
  - **Regs (Scene Registers)**: 장면 단위 분류 축 정의.
- **작업 영역**: `Editor` / `Source` / `Library` 전환, 줄 이동·삽입·삭제, 폴더/워크숍에서 바로 가져오기(`Send to Taxonomy`), `Compile`, `Aa − 10px +` 태그 칩 글자 크기 조절.
- **실시간 피드백**: **Flow Result** 실시간 미리보기, **Library** (`Reach` 정렬 + Rust `compute_reach` 계산 + 상위 그룹 선점 표시), 대량 가상화 편집.

---

## 3. Recombiner

Tag Taxonomy에서 분류된 프롬프트 그룹과 Scene Register, 추가 규칙(`enabledExtraRules`), `minTagCount` 임계치를 조합해 정제된 프롬프트 세트를 재조합하고 내보냅니다.

---

## 4. AI Composer (상주 PyTorch JSON-RPC 워커)

`tools/v3/ml_worker.py` 상주 PyTorch CUDA JSON-RPC 2.0 워커를 통해 LoRA 프롬프트 생성(`lora_produce`), 재학습(`lora_retrain`), 롤백, ComfyUI HTTP 큐 직접 전송을 실행합니다.

- **온디맨드 팩 자동 설치**: 표준 인스톨러(`ComfyView-Setup.exe`) 사용 시 앱 내에서 SHA-256 검증이 내장된 Base/CPU/CUDA 팩을 원클릭으로 내려받아 활성화할 수 있습니다(완전 오프라인 환경은 `ComfyView-Full-Offline-Setup.exe` 사용).
- **유휴 VRAM 자동 언로드**: 지정된 유휴 시간이 지나면 GPU VRAM을 자동으로 해제(`unload_vram`)해 ComfyUI 이미지 생성과 VRAM 충돌을 방지합니다.
- **즉시 취소 (Win32 Job Object)**: 실행 중 취소 시 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`로 하위 `python.exe` 프로세스를 잔존 없이 즉시 종료합니다.
