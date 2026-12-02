# ComfyView UX & System Usability Guidelines

> **문서 목적:** ComfyView의 이중 사용자 접점인 **Desktop Workspace**([apps/comfyview-gpui](../apps/comfyview-gpui))와 **Mobile Feed**([mobile_index.html](../crates/mobile-core/src/mobile_index.html))에서 QHD/4K 고해상도 데스크톱과 모바일 터치 환경 모두 **일관된 완성도와 예측 가능한 사용성(Usability)**을 보장하기 위한 설계 표준입니다.
> **연관 문서:** 도메인 용어 기준은 [GLOSSARY.md](../GLOSSARY.md), 서피스별 단위·밀도 편차의 결정 배경은 [ADR-0001](./adr/0001-dual-surface-density-and-units.md), 런타임/동시성 불변식은 [CODING_STANDARDS.md](../CODING_STANDARDS.md)를 참조합니다.

---

## 1. 5대 핵심 사용성 원칙 (Core Principles)

1. **시각적 위계 (Visual Hierarchy):** 한 화면에서 사용자가 가장 먼저 봐야 할 정보와 수행해야 할 핵심 행동(CTA)이 크기·굵기·대비·여백으로 즉시 구분되어야 합니다.
2. **인지 부하 최소화 (Progressive Disclosure):** 현재 과업에 필수적인 정보만 먼저 노출하고, 부가 정보와 고급 설정(`Prompt Studio`, `Image Tools`, `Settings`, 메타데이터 상세)은 사용자 인터랙션 이후 단계적으로 드러냅니다.
3. **일관성과 예측 가능성 (Consistency):** 같은 기능은 서비스 전체에서 동일한 모양, 위치, 용어([GLOSSARY.md](../GLOSSARY.md))를 사용합니다. 독창성보다 학습 비용 절감이 우선합니다.
4. **즉각적 피드백과 복구 가능성 (Feedback & Forgiveness):** 모든 사용자 입력에는 즉각적인 시스템 반응이 따라야 하며, 실수했을 때 되돌리기(`Undo`)나 명확한 복구 경로를 제공합니다.
5. **보편적 접근성 (Universal Accessibility):** 색상이나 마우스 등 특정 감각·입력 방식에만 의존하지 않으며, 해상도·OS 배율·환경이 달라져도 핵심 과업을 완수할 수 있어야 합니다.

---

## 2. 공간, 고해상도 대응 및 물리적 조작 기준 (Dual-Surface Ergonomics)

ComfyView는 네이티브 Direct3D 11.1 워크스테이션과 모바일 웹 SPA를 함께 운영하므로 공간 단위와 물리적 조작 기준을 서피스별로 매핑합니다([ADR-0001](./adr/0001-dual-surface-density-and-units.md)).

| 항목 | **Desktop Workspace** (`apps/comfyview-gpui`) | **Mobile Feed** (`crates/mobile-core/src/mobile_index.html`) |
| :--- | :--- | :--- |
| **기본 단위 및 배율** | GPUI 논리 픽셀 `px()` (`4/8` DIP 리듬; Windows OS DPI `125%/150%/200%` 자동 추종) | CSS `rem` (`0.25rem`/`0.5rem` 리듬, `env(safe-area-inset-*)`, `clamp()`) |
| **정보 밀도 (Density)** | **`Compact` (`0.75x`) 기본** — 이미지 캔버스와 다중 패널 탐색 면적 극대화 | **`Comfortable` (`1.25x`) 터치 기본** — 한 손 엄지 조작 최적화 |
| **다중 패널·폭 제어** | 부모 `Bounds` 기반 계산 + 사이드바 폭 클램프(`180–800px`), 작업 캔버스는 전체 폭 활용, 모달/폼은 적정 최대 폭 제한 | 단일 열 폼·바텀 시트(`max-width: 34rem`), 피드·그리드는 전체 뷰포트 활용 |
| **클릭/터치 영역 (Hit Target)** | **주요 모달 푸터·폼 제출·빈 화면 CTA·파괴적 액션 주변:** `>= 28–32px`, 안전 간격 `>= 8px`(`gap_2`)<br>**고밀도 툴바·헤더 보조 컨트롤:** `24–28px`(`gap_1 = 4px` 허용)<br>**가상화 태그 칩·인라인 닫기:** `20–24px` 허용 | **핵심 터치 버튼(피드 Keep/Trash 등):** `>= 44–48px`(`2.75–3rem`)<br>**상단/하단 소형 액션 바·토스트 Undo:** `>= 40–44px`(인접 타일 간섭이 없는 범위에서 패딩 또는 `::before` 투명 히트 영역 확장), 바 내부 간격 `>= 0.5rem`(`8px`) |

### 근접성, 타이포그래피 및 명도 대비 (WCAG AA)
* **근접성의 법칙:** 관련 요소는 가깝게(`4–12px` / `0.25–0.75rem`), 서로 다른 그룹은 멀게(`16–32px` / `1–2rem`) 배치하며 구분선보다 여백으로 먼저 구조를 나눕니다.
* **타이포그래피:** 본문·폼 입력은 왼쪽 정렬과 충분한 행간(`1.4–1.6`)을 유지하고, 혼합 RTL/CJK/Windows 경로는 `bidi_ltr_path`로 방향 반전을 방지합니다.
* **다크 테마 명도 대비 (WCAG AA):**
  * 일반 텍스트는 배경 대비 **`4.5:1` 이상**, 큰 텍스트·핵심 아이콘·활성 경계선은 **`3:1` 이상**을 확보합니다.
  * 표준 다크 텍스트 토큰([theme.rs](../apps/comfyview-gpui/src/theme.rs), [mobile_index.html](../crates/mobile-core/src/mobile_index.html)):
    * `TEXT_PRIMARY` (`#f4f4f5`) / `TEXT_SECONDARY` (`#a3a3a3`): 주 텍스트 및 보조 메타데이터 (`>= 6.7:1`).
    * `TEXT_MUTED` / `--fg-faint` (`#8a8a8a`): 보조 안내문·빈 상태 설명·라벨 (`SOLID_BASE`~`SOLID_ELEMENT` 전 구간 `>= 4.6:1`).
    * `TEXT_FAINT` / `--fg-ghost` (`#6e6e6e`): 장식용 구분자·비활성 힌트 전용 (읽어야 하는 본문·빈 상태 문구에 사용 금지).
* **색상 단독 전달 금지:** 오류·경고·선택·`Keep`/`Trash` 상태는 색상만으로 알리지 않고 **아이콘, 텍스트 라벨, 배지/체크마크**를 반드시 병행합니다.

---

## 3. 인터랙션, 폼 및 상태 설계 (Interaction & States)

### 버튼 위계
* **Primary (채움 + 강조색 `ACCENT_BLUE`):** 한 화면 또는 모달당 **단 1개**만 사용하여 최우선 행동(예: 폴더 미열림 시 `Open Folder`, 모달 확정 버튼)을 명확히 합니다.
  * **금지 규칙:** `Debug`, `Settings`, `Prompt Studio`, `Image Tools` 같은 **Overlay/패널 열림 토글 표시**에는 `ButtonVariant::Primary`를 사용하지 않고 활성 틴트/보더(`TINT_INFO` + `ACCENT_BLUE` border)로 상태를 표현합니다.
* **Secondary (외곽선 또는 연한 채움):** 보조 행동(필터, 열기, `Random`, `Undo` 토스트 액션 등).
* **Tertiary (Ghost 텍스트/아이콘만):** 우선순위가 낮은 취소, 닫기(`X`), 보조 링크.
* **Destructive (위험 강조색 `TINT_DANGER` / `ACCENT_RED`):** **Trash**는 `Undo` 복구 경로를 제공하고, **Permanent Delete**·DB 초기화·`Folder Actions` 일괄 이동은 반드시 **Confirmation Dialog**를 거칩니다.

### 필수 상태(State) 정의
* **인터랙티브 요소 5대 상태:** `Default`, `Hover`, `Focus`(키보드 포커스 링 유지), `Active`, `Disabled`(비활성 사유를 툴팁이나 문구로 인지 가능).
* **데이터 화면 4대 상태:**
  * **Loading:** 0.3초 이상 지연 시 진행 표시(`Indexing X/Y (Z%)`, 스피너), 1초 이상 지연 시 진행률 및 취소 경로 제공.
  * **Empty (맥락형 CTA 필수):** 단순 "No data" 대신 원인별 첫 행동 버튼을 제공합니다.
    * 폴더 미열림 → **`[Open Folder]`** (`Primary`)
    * 검색/필터 결과 0건 → **`[Clear Filters]`** (`Primary`)
    * 빈 폴더 → **`[Open Folder]`** (`Primary`) + 드롭 안내
  * **Error:** `Cause + Remedy` 형식의 원인 설명과 재시도(`Retry`) 또는 복구 경로 제공.
  * **Overflow:** 긴 파일명·경로는 `bidi_ltr_path` + 말줄임 처리, 대량 이미지/태그는 `MasonryGrid`·`TagPickerGrid` 가상화 렌더링으로 대응합니다.

### 입력 폼(Form) 및 피드백 패턴
* **폼 기본기:** 상단 고정 라벨을 유지하며(`Placeholder`는 예시 용도 한정), 단일 열 배치를 기본으로 하고 입력 중 강제 에러 대신 `onBlur` 또는 제출 시 검증(수정 시 즉시 해제)을 적용합니다.
* **피드백 패턴 선택 기준:**

| 상황 | 권장 패턴 | ComfyView 구현 기준 |
| :--- | :--- | :--- |
| 가벼운 결과 알림 (복사됨, 설정 저장됨) | **Toast** (`3s` 자동 소멸) | `ToastLevel::Info` / `Success` (`3000ms`), 수동 닫기 `X` |
| 되돌릴 수 있는 파일 이동 (**Keep** / **Trash**) | **Action Toast** (`5s` + 인라인 `[Undo]`) | `ToastQueue::push_undoable` (`5000ms`) + 클릭 즉시 `UndoLastMove` |
| 작업 실패 / 오류 알림 | **Error Toast** (`7s`) 또는 **Inline Error** | `ToastLevel::Error` (`7000ms`), 폼 필드 오류는 입력창 바로 아래 인라인 표시 |
| 시스템 전반 경고 (오픈 LAN 비밀번호 미설정 등) | **Banner** (인라인 고정 경고) | 상태 해소 시까지 유지 |
| **Permanent Delete** / `Folder Actions` 일괄 이동 | **Confirmation Dialog** | 영향 범위 미리보기 + 명시적 확인 전 실행 금지 |

---

## 4. 프로그램 설계 및 시스템 사용성 표준 (System & Engineering Usability)

### 반응 속도 및 체감 성능 (Response Time Limits)
* **`<= 0.1s` (`100ms`):** 뷰 전환, 선택 토글, 단축키 반응은 로딩 표시 없이 즉시 반영합니다.
* **`0.1 ~ 1s`:** `Keep`/`Trash` 등 빠른 파일 연산은 백그라운드 실행 후 즉시 리스트 반영 및 `Undo` 토스트를 제공합니다.
* **`1 ~ 10s`:** 폴더 인덱싱, `Move to NAS`, 배치 크롭/변환 등은 진행률 표시와 취소/중단 경로를 제공합니다.
* **`> 10s`:** 동기식 대기를 금지하고 `AppTokioRuntime`·`Rayon`·상주 `ml_worker.py` 비동기 작업으로 분리하며, 완료/실패 시 토스트로 통지합니다.
* **메인 스레드 비차단:** GPUI `smol` 포그라운드와 `render()`에서 디스크 I/O·메타데이터 파싱·HTTP·ML RPC를 절대 블로킹하지 않습니다([CODING_STANDARDS.md](../CODING_STANDARDS.md)).

### 상태 보존 및 오류 허용성 (Persistence & Fault Tolerance)
* **상태 영속성:**
  * **Desktop Workspace:** 최근 폴더, 폴더별 마지막 인덱스, 뷰 모드, 컬럼 수, 사이드바 폭, 단축키·필터를 `app_data_dir()/settings.json`에 원자적으로 보존합니다.
  * **Mobile Feed:** 현재 폴더·정렬·스크롤 맥락과 되돌리기 스택을 세션/히스토리 상태와 동기화합니다.
* **중복 실행 방지 및 실패 복구:** 비동기 작업 실행 중에는 `is_busy()` 상태로 버튼을 잠그되, 런타임 스폰 실패(`Err`)를 포함한 **모든 종료 경로에서 반드시 진행 상태를 해제하고 오류 피드백을 노출**합니다.
* **비동기 경쟁 상태(Race Condition) 차단:** 폴더 스캔(`scan_gen`), 풀해상도 디코드(`is_full_res_result_fresh`), 태그 자동완성 디바운스에 세대 토큰/취소 가드를 적용해 느린 이전 응답이 최신 화면을 덮어쓰지 못하게 합니다.
* **관대한 입력 정규화 (Postel's Law):** 경로 구분자(`normalize_path`), NAS URL/루트 공백(`tidy_nas_config`), NSFW 쉼표 태그(`parse_nsfw_tags`), 검색 결과 폴더명(`sanitize_search_folder_name`)은 오류를 내기 전에 자동 정규화합니다.
* **단축키 및 IME 안전성:** **Desktop Workspace**는 Windows `Ctrl` 조합(`Ctrl+Z`, `Ctrl+Alt+D`)과 `Esc` 계층 스택(`EscapeLayerStack`)을 지원하고 Win32 한글 IME 조합 중(`is_win32_imm_composing`) 단일 키 누수를 차단합니다. **Mobile Feed** 웹 키보드 핸들러는 `metaKey || ctrlKey`를 모두 수용합니다.

---

## 5. 툴팁 및 튜토리얼(온보딩) 가이드라인

1. **자명한 UI 우선 (Self-Explanatory First):** 툴팁으로 나쁜 라벨이나 불명확한 아이콘을 덮지 않습니다.
2. **툴팁 허용 범위:** 아이콘 전용 버튼 명칭(`Settings`), 단축키 안내(`Undo last move (Ctrl+Z)`), 잘린 전체 경로 원문 표시, 1–2줄 이내 간결한 안전 안내(`Move to _Trash (Ctrl+Z to undo)` / `Delete permanently (confirmation required)`).
3. **툴팁 금지 사항:** 필수 입력 제약 조건 은닉, 클릭 가능한 링크/버튼 삽입(필요 시 Popover/Dialog 사용), 장문 설명.
4. **온보딩 우선순위:** 별도 강제 투어 대신 **맥락형 Empty State CTA**(`[Open Folder]` / `[Clear Filters]`)와 드래그 앤 드롭 안내로 첫 행동을 바로 실행하게 유도합니다.

---

## 6. UX 라이팅 및 접근성 최소 기준

### UX 라이팅 (Concise Action-Verb English)
ComfyView 제품 UI 카피(데스크톱 & 모바일 공용)는 도메인 일관성을 위해 **간결한 동사형 영문**으로 통일합니다.
* **구체적 동사형 버튼:** 모호한 `OK / Yes` 대신 구체적 행동을 명시합니다.
  * *Good:* `Open Folder`, `Clear Filters`, `Move to NAS`, `Delete Permanently`, `Undo`
* **오류 메시지 공식 (`Cause + Remedy`, 2줄 이내):**
  * *Bad:* `Invalid input (Error 400)`
  * *Good:* `"70000" is out of range (1–65535)` / `No NSFW keywords configured (set them in Settings).`
* **용어 일관성:** [GLOSSARY.md](../GLOSSARY.md)의 표준 용어(`Triage`, `Keep`, `Trash`, `Permanent Delete`)를 사용하고 은퇴 용어(`Peaking`)를 사용자 노출 카피에 쓰지 않습니다.

### 접근성 최소 기준 (Accessibility Floor)
1. **키보드 완결성:** **Desktop Workspace**는 `FocusHandle`·`EscapeLayerStack`·커스터마이즈 단축키로 핵심 탐색과 닫기를 지원하고 포커스 링(`theme.colors.ring`)을 유지합니다. **Mobile Feed**는 `<button>`/`aria-label`/`alt` 시맨틱 마크업을 지킵니다.
2. **모달 포커스 & `Esc`:** **Confirmation Dialog**와 **Overlay**는 `Esc`로 최상위 계층부터 안전하게 닫히며, 모달 열림 중 배경 단축키와 외부 파일 드롭을 차단합니다.
3. **모션 절제:** 전환 애니메이션은 `150–300ms` 이내로 유지하며, **Mobile Feed**는 `@media (prefers-reduced-motion: reduce)`를 준수합니다.

---

## 7. 배포 전 사용성 체크리스트 (Usability Checklist)

- [ ] **3초 테스트:** 처음 열린 화면에서 목적과 핵심 Primary CTA 1개(`Open Folder` 등)를 3초 안에 찾을 수 있는가?
- [ ] **이중 서피스 대응:** Desktop QHD/4K OS 배율(`125%/150%/200%`) 및 Mobile 뷰포트에서 레이아웃 깨짐이나 과도한 밀도 저하가 없는가?
- [ ] **조작 안전성:** 모달/CTA/파괴적 버튼(`Keep` ↔ `Trash`/`Delete`) 간격이 `>= 8px`이며, 모바일 액션 바·토스트 버튼 터치 영역이 `>= 40–48px`인가?
- [ ] **명도 대비:** `TEXT_PRIMARY`/`TEXT_SECONDARY`/`TEXT_MUTED` 등 읽어야 하는 모든 텍스트가 WCAG AA `4.5:1` 이상인가?
- [ ] **예외 상태 완비:** Loading, 맥락형 Empty CTA(`Open Folder` / `Clear Filters`), Error(복구·해제 포함), Overflow(가상화·Bidi 경로)가 모두 구현되어 있는가?
- [ ] **비동기 안전성:** 중복 실행 잠금(`is_busy`) + 스폰 실패 시 상태 리셋, 세대 토큰(`scan_gen`) 경합 차단, 10초 이상 작업의 비동기 분리가 지켜지는가?
- [ ] **복구성:** **Keep**/**Trash** 실행 후 5초 인라인 `[Undo]` 토스트와 `Ctrl+Z`로 복구 가능하며, **Permanent Delete**·`Folder Actions`는 **Confirmation Dialog**를 거치는가?
- [ ] **라이팅 & 접근성:** 동사형 영문 라벨과 `Cause + Remedy` 오류 문구, `Esc` 계층 닫기, 한글 IME 가드, `prefers-reduced-motion`이 적용되어 있는가?
