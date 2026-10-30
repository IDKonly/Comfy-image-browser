# `r6_argon` — 모델 기획, 학습 전략 및 설계 의도 문서

**작성일:** 2026-10-24  
**대상 시스템:** ComfyView `v3` 프롬프트 생성기 (`tools/v3/`, `tools/multicast/`)  
**기반 검증 데이터:** `r4` (모델 비교 라운드), `r5` (`explore_round`, 5개 탐색 전략 × 400 슬롯), `lm` (`m3`) 및 `lm_replay` 임베딩·문맥 분포 실측 분석

---

## 1. 기획 배경 및 핵심 문제의식

`v3` 프롬프트 생성기의 근본적 기획 의도는 **"단순히 기존 프롬프트의 고빈도 태그 세트를 암기해 재생산하는 것이 아니라, 어휘(태그) 간 의미적·구조적 상관관계를 이해하여 자연스러우면서도 기존 폴더에 없던 신규 조합과 미사용 태그를 발굴하는 것"**에 있다.

그러나 `r4` 및 `r5` 실측 결과와 모델 내부 임베딩(`tok.weight`) 및 문맥 조건부 확률 분포($P(w_t \mid w_{<t})$)를 정량 분석한 결과, 기존 `m3` / `lm_replay` 아키텍처에는 기획 의도와 실제 작동 사이에 **4가지 구조적 괴리(Structural Bottlenecks)**와 **2가지 탐색 루프 편향(Loop Biases)**이 존재함이 확인되었다.

### 1.1 `r5` 탐색 라운드 실측 요약 (`v3.explore_round read`)

| Arm | 역할 및 설정 | Trash (전체 / Solo / Pair) | Keep (전체 / Solo / Pair) | NewTag 비율 | Keep \| NewTag | Found (100장당 신규 태그 Keep) |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: |
| **`base`** | `m3` 기본 모델 ($T=1.0$) | 1.8% (1.0% / 2.5%) | **14.7%** (22.5% / 7.0%) | 0.0% | — | 0.00 |
| **`replay`** | `lm_replay` (10% 사전학습 리플레이) | 2.0% (1.5% / 2.5%) | **14.2%** (21.0% / 7.5%) | 0.0% | — | 0.00 |
| **`novel`** | `lm_replay` + 미사용 태그 로짓 보너스(`+8.0`, 최대 2개) | 3.0% (**0.5%** / 5.5%) | 13.0% (**20.0%** / 6.0%) | 33.3% | 8.3% | 2.75 |
| **`hot`** | `m3` 고온 샘플링 ($T=1.3$) | 3.7% (2.5% / 5.0%) | 9.8% (14.5% / 5.0%) | 0.0% | — | 0.00 ($p=0.031$ 열위) |
| **`must`** | `m3` + 미사용 태그 1개 강제 주입 (`<given>`) | 4.0% (2.0% / 6.0%) | 8.7% (13.5% / 4.0%) | 100.0% | 8.7% | **8.75** |

### 1.2 정량적으로 입증된 4대 구조적 병목

1. **계열 관계(Paradigmatic, 대체재)와 통합 관계(Syntagmatic, 공기재)의 혼동 (`wearing` 단일 Step 셔플 문제)**
   - **현상:** `lm_replay` 임베딩에서 상의 태그 간 코사인 유사도(`shirt` ↔ `sweater`: `+0.073`)보다 상·하의 공기 태그 간 유사도(`shirt` ↔ `pleated skirt`: `+0.140`, `sweater` ↔ `black skirt`: `+0.243`)가 2~3배 높게 형성됨. 또한 문맥에 `collared shirt`가 주어졌을 때 다음 토큰으로 `pleated skirt`(11.69배)뿐 아니라 다른 상의/아우터인 `cardigan`(13.25배), `jacket`(7.87배), `shirt`(7.02배), `sweater`(1.77배)의 확률까지 동시에 급증함.
   - **원인:** `lm.py`의 `encode()`가 모든 의상 태그(2,590종)를 단일 `wearing` 단계(`step = 4`)에 넣고 매 에폭 무작위 셔플(`rng.shuffle`)함. 특히 전체 의상 포함 프롬프트(45,895줄)의 **93.4%(42,865줄)**가 기본 의상 명사(`shirt`, `skirt` 등)와 수식 태그(`collared shirt`, `pleated skirt` 등)를 동시에 포함하고 있는데, 무작위 셔플로 인해 절반의 에폭에서는 `collared shirt` → `shirt` 역순으로 학습되고, 상의(`shirt`)와 하의(`pleated skirt`)의 전후 순서도 매번 뒤집힘.
   - 그 결과 가중치가 묶인(`out.weight = tok.weight`) 자기회귀 트랜스포머가 **"같은 자리를 놓고 경쟁하는 상의 대체재(Paradigmatic)"**와 **"한 코디 안에서 함께 등장하는 상·하의 세트(Syntagmatic)"**를 구분하지 못함.

2. **단부루 브릿지 태그의 문맥 기아(Context Starvation) 및 `AdamW` 가중치 감쇠(Weight Decay) 소실**
   - **현상:** 코퍼스 어휘의 빈도·출처별 Top-5 최근접 이웃의 동일 Tree Step 일치율을 측정한 결과:
     - 사용자 폴더 고빈도(`mine >= 100`): **84.4%** (최대 앵커 유사도 `0.422`)
     - 사용자 폴더 중빈도(`mine 20..99`): **73.3%**
     - 라이브러리 사전학습(`lib_pre >= 20`): **69.1%**
     - 단부루 브릿지 상한(`danbooru == 20`): **32.9%** (최대 앵커 유사도 `0.218`)
     - 단부루 브릿지 저빈도(`danbooru 5..19`): **26.0%** (무작위 벡터 노이즈 바닥 수준인 `0.212`와 동일)
   - **원인:**
     1. `danbooru_pool.py`가 `PER_TAG = 20` 상한으로 단일 패스 추출만 수행하여, 브릿지 태그 2,051개 중 **49.0%(1,006개)가 5회 미만의 문맥**만 부여받음(중앙값 5회).
     2. `lm.py`가 `AdamW(weight_decay=0.05)`를 임베딩 행렬(`tok.weight`)에까지 일괄 적용함. 파이토치의 `AdamW`는 매 배치마다 **등장하지 않은 모든 토큰의 임베딩에도 `1 - lr * wd` 감쇠를 적용**하므로, 전체 840 배치 중 1~2회만 등장하는 단부루 희귀 태그는 나머지 99.8%의 배치에서 원점($0$) 방향으로 수축하고 미세조정 리플레이(`--replay 0.1`, 단부루 줄당 에폭별 샘플링 확률 5.5%)에서 사실상 소멸됨.

3. **단부루/사전학습 태그의 Facet 미분류(`comp:unclassified`) 및 `step = 0` (`her`) 오분류 오염**
   - **현상:** 단부루 전용 태그의 **36.2%(490개)**가 `comp:unclassified`로 빠져 문장 맨 끝 쓰레기통 단계(`rest`, `step = 7`)에 배치되었고, **26.4%(357개)**는 `comp:character`(`step = 0`, `her`)로 오분류됨.
   - **원인:**
     1. 어휘 분류기가 부분 문자열 매칭에 의존하여 `armchair`, `wheelchair`, `chair position`(단어 내 `h-a-i-r` 포함), `black hairband`, `chinese hairpin`(장신구), `adjusting hair`, `tying hair`, `covering breasts`, `hand between thighs`(포즈·손 동작), `dilated pupils`(표정) 등을 모두 `her`(`step = 0`, 캐릭터 고유 외형)로 분류함.
     2. `treegen.py`의 `Facets`가 `groups.json`에서 2,068개 태그의 `group:*` 정보(`group:attire`, `group:posture`, `group:gestures`, `group:accessories`, `group:backgrounds`, `group:face tags`, `group:image composition` 등)를 이미 읽어두고도, 정작 `TREES` 규칙에서는 이를 거의 참조하지 않아 2,000여 개 태그가 `rest`(`step = 7`)로 탈락함.

4. **폐루프(Closed-Loop) 재학습 시 신규 발굴 Keep 프롬프트의 희석 및 탐색 보상 편향**
   - `kept_store.json`을 통해 환류된 신규 Keep 프롬프트(200~300줄)가 기존 폴더 코퍼스(19,983줄)에 1:1로 섞여 약 1% 비중しか 차지하지 못함.
   - `loop.py`의 톰슨 샘플링(`reward="found"`)이 신규 태그 강제 비율이 다른 `novel`(33.3%)과 `must`(100%)에 비대칭적으로 작용하여, Solo에서 20.0% Keep / 0.5% Trash를 기록한 `novel` 대신 Trash가 높은 `must`(8.1:1)로만 탐색 예산을 몰아줌. 또한 `pair`(2인) 캐스트에서 손·포즈 부하가 큰 미검증 태그가 강제 주입될 때 Trash율이 1.0% → 6.0%로 급증함.

---

## 2. `r6_argon`의 5대 구조적 보완 전략 (Architectural Improvements)

`r6_argon`은 모델 파라미터 크기(4 layers, 256 dim, 4 heads, context 112)나 추론 속도를 희생하지 않으면서, **학습 데이터의 구문론적 순서(Syntactic Ordering), 브릿지 밀도(Bridge Density), 옵티마이저 정규화 분리(Decoupled Weight Decay), 계층적 리플레이(Stratified Replay), Facet 분류기 정밀화**를 통해 위 병목을 정면으로 해결한다.

```mermaid
flowchart LR
    subgraph Data["1. 코퍼스 및 브릿지 고밀도화"]
        Pool["danbooru_pool.jsonl\n(49,270 posts)"] -->|"2-Pass 고밀도 선택\n(MIN_CONTEXTS=15, PER_TAG=60)"| Bridge["danbooru_bridge_r6_argon.json\n(모든 신규 태그 15~60 문맥 보장)"]
        FacetFix["정밀 Facet & Group 매핑\n(step=0 오염 제거 + group:* 연결)"] --> Build["lm.py build"]
        Bridge --> Build
    end

    subgraph Order["2. 구문론적 Sub-step 정렬 (Paradigmatic 분리)"]
        Build --> SubStep["의상 슬롯 Coarse-to-Fine 정렬\nwhole → top → bottom → outer → under → legwear → footwear\n(각 슬롯 내 Base 명사 → #said 수식어 순)"]
    end

    subgraph Train["3. 학습 및 리플레이 최적화"]
        SubStep --> Opt["임베딩 Weight Decay 분리\n(tok.weight wd=0.0, Transformer wd=0.05)"]
        Opt --> Replay["계층적 리플레이 (Stratified Replay)\n(lib_pre + danbooru_extra 균등 보장 + keeps 4x 오버샘플링)"]
    end
```

### 전략 1: 의상 단계(`wearing`)의 Coarse-to-Fine 슬롯 Sub-step 정렬 (`lm.py`)
- **설계 의도:** 자기회귀 트랜스포머가 **같은 의상 슬롯 내의 대체재(Paradigmatic: `shirt` vs `sweater` vs `blouse`)**와 **서로 다른 슬롯 간의 코디 결합(Syntagmatic: `top` → `bottom` → `outer` → `legwear` → `footwear`)**을 구조적으로 분리해 학습하도록 만든다.
- **구현 메커니즘:**
  - `corpus.json`의 상위 트리 단계(`steps`: `0..7` / `0..11`)는 기존 `gen.py` 등과의 100% 하위 호환성을 위해 그대로 유지한다.
  - `lm.py`의 `encode()` 내부에서 의상 단계(`wearing`, `s == 4`)의 태그들을 `scene.row(tag)`의 신체/슬롯 상태(`wear:*`)에 따라 다음의 **고정된 계층 순서 `(s, slot_order, is_modifier)`**로 정렬하고, **동일한 `(s, slot_order, is_modifier)` 버킷 내부에서만 에폭별 셔플**을 수행한다:
    1. `slot 0` (`wear:whole` / 전신 상태): `dress`, `school uniform`, `swimsuit`, `kimono`, `leotard` 등
    2. `slot 1` (`wear:top` / 상의): 기본 명사(`shirt`, `sweater`, `blouse`, `t-shirt`, `camisole`, `crop top`, `hoodie`, `tank top`) → 수식어(`#said`: `white shirt`, `collared shirt`, `ribbed sweater`) → 소매/칼라 디테일(`long sleeves`, `short sleeves`, `sailor collar`)
    3. `slot 2` (`wear:bottom` / 하의): 기본 명사(`skirt`, `shorts`, `pants`, `miniskirt`, `jeans`) → 수식어(`#said`: `pleated skirt`, `black skirt`, `denim shorts`) → 하의 디테일
    4. `slot 3` (`wear:outer` / 아우터): 기본 명사(`jacket`, `coat`, `cardigan`, `vest`, `blazer`) → 수식어(`#said`: `black jacket`, `open cardigan`)
    5. `slot 4` (`wear:under top` / 상의 속옷)
    6. `slot 5` (`wear:under bottom` / 하의 속옷)
    7. `slot 6` (`wear:legwear` / 레그웨어): 기본 명사(`thighhighs`, `pantyhose`, `socks`, `kneehighs`) → 수식어(`#said`: `black thighhighs`, `white socks`)
    8. `slot 7` (`wear:footwear` / 신발): 기본 명사(`shoes`, `boots`, `high heels`, `loafers`, `sandals`, `sneakers`) → 수식어(`#said`: `black shoes`, `thigh boots`)
    9. `slot 8` (기타 의상 디테일 및 노출 요소): `gloves`, `frills`, `apron` → `bare shoulders`, `collarbone`, `midriff`, `navel`
- **기대 효과:**
  - `shirt`와 `sweater`는 언제나 `(4, 1, 0)` 위치에서 동일한 좌측 문맥을 공유하고 동일한 우측 문맥(`(4, 1, 1)` 상의 수식어 및 `(4, 2, 0)` 하의)을 예측하므로, 두 어휘의 임베딩이 진정한 **상의 대체재(Paradigmatic class)**로 정렬된다.
  - 기본 명사(`shirt`)가 수식어(`collared shirt`)보다 항상 먼저 오므로, `collared shirt` 뒤에 `shirt`가 역방향으로 예측되던 현상(7.02배 왜곡)이 원천 차단된다.

### 전략 2: 정밀 Facet 분류 및 `step = 0` (`her`) 오염 제거 (`treegen.py`)
- **설계 의도:** 캐릭터의 영구적 외형(`her`, `step = 0`)에 포즈·손 동작·가구·머리 장신구가 섞여 들어가는 것을 막고, `groups.json`의 풍부한 도메인 분류를 `TREES` 의사결정 트리에 전면 연결한다.
- **구현 메커니즘:**
  1. **부분 문자열 오분류 교정:**
     - `"chair"` 포함 태그(`armchair`, `wheelchair`, `chair position`): `comp:character` 제거 후 `state:surface` / `state:position` 부여.
     - 머리 장신구/도구(`hairband`, `hairpin`, `hairclip`, `hair ornament`, `hair bow`, `hair ribbon`, `hair flower`, `hair bell`, `hair bobbles`, `hair rings`, `hair tubes`, `hair stick`, `hair brush`, `hair dryer`): `comp:character` 제거 후 `comp:accessory` 부여.
     - 동작/상호작용 동사(`adjusting`, `brushing`, `drying`, `playing with`, `tucking`, `twirling`, `tying`, `ruffling`, `covering`, `holding`, `grabbing`, `kissing`, `biting`, `licking`, `poking`, `touching`, `lifting`, `spreading`, `floating`, `flowing`): `comp:action` 부여.
     - 남성 속성(`* boy`, `* male`, `bare pectorals`, `chest hair`) 및 `scene.row(t).get("male")`: `role:male` 부여.
     - `_char(f)` 조건 강화: `hands`, `comp:action`, `comp:pose`, `state:posture`, `state:lean`, `state:surface`, `state:position`, `state:eyes`, `state:mouth`, `comp:expression`, `role:emotion`, `comp:accessory`, `undress`, `camera`, `tpo`가 있는 태그는 절대 `her`(`step = 0`)로 들어가지 않도록 격리.
  2. **`groups.json` Facet의 `TREES` 전면 반영:**
     - `camera`: `group:image composition`, `group:lighting` 추가
     - `tpo`: `group:backgrounds`, `group:locations`, `group:real world locations` 추가
     - `doing` / `pose`: `group:posture`, `group:gestures`, `group:verbs and gerunds` 추가
     - `wearing`: `group:attire`, `group:fashion style`, `group:list of armor`, `group:sleeves` 추가
     - `face`: `group:face tags`, `group:eyes tags` 추가
     - `accessory`: `group:accessories`, `group:headwear`, `group:neck and neckwear` 추가
     - `act` (NSFW): `group:sex acts`, `group:bdsm and torture` 추가

### 전략 3: 2-Pass 고밀도 단부루 브릿지 선별 (`danbooru_pool.py`)
- **설계 의도:** 문맥이 2~4개뿐이어서 임베딩이 노이즈로 전락하는 1,006개의 저밀도 태그를 배제하고, **모델에 가르치는 모든 단부루 신규 태그가 최소 15개 이상(최대 60개)의 양질의 브릿지 문맥을 갖도록 보장**한다.
- **구현 메커니즘:**
  - `danbooru_pool.py select`에 `--per-tag` (기본 60), `--min-contexts` (기본 15), `--known` (기본 0.80), `--out` 옵션을 추가하고 **2-Pass 선별 알고리즘**을 적용한다.
  - **Pass 1:** `danbooru_pool.jsonl`(49,270 포스트)에서 도메인/품질 필터를 통과하고 라이브러리 어휘 비율이 `>= KNOWN`인 모든 후보 포스트를 스캔하여, 각 신규 태그가 가질 수 있는 최대 브릿지 문맥 수를 집계한다.
  - **Pass 2:** 가용 문맥 수가 `>= MIN_CONTEXTS`(15회)인 검증된 신규 태그(`viable`)만 학습 타깃으로 삼고, 포스트당 타깃 태그의 문맥이 `PER_TAG`(60회)에 도달할 때까지 고득점(`score`) 순으로 브릿지 라인을 수집한다. 이때 문맥 수가 15회 미만인 우발적 희귀 태그는 브릿지 라인에서 제외하여 어휘집(`vocab`)이 저빈도 노이즈 태그로 오염되는 것을 방지한다.

### 전략 4: 임베딩 가중치 감쇠 분리(Decoupled Weight Decay) 및 계층적 리플레이 (`lm.py`)
- **설계 의도:** 희귀 태그와 브릿지 태그가 등장하지 않는 배치에서 임베딩 벡터가 0으로 수축하는 현상을 막고, 미세조정 단계에서 라이브러리 사전학습(`lib_pre`), 단부루 브릿지(`extra`), 신규 Keep 프롬프트(`keeps`)가 균형 있게 학습되도록 한다.
- **구현 메커니즘:**
  1. **임베딩 `weight_decay = 0.0` 분리:**
     - `net.tok.weight`(= `net.out.weight`)와 `net.pos.weight`, `LayerNorm` 파라미터에는 `weight_decay = 0.0`을 적용하고, 트랜스포머 어텐션 및 FFN 가중치 행렬에만 `weight_decay = 0.05`를 적용한다.
     - 이를 통해 희귀/브릿지 토큰이 등장하지 않는 배치에서는 해당 토큰의 임베딩이 감쇠되지 않고 학습된 문맥 위치를 그대로 보존한다.
  2. **계층적 리플레이 (Stratified Replay):**
     - 미세조정 에폭에서 `--replay` 비율(예: `0.20`)만큼 사전학습 데이터를 섞을 때, `lib_pre`(라이브러리 사전학습)와 `extra`(단부루 브릿지)를 단일 풀에서 무작위 추출하지 않고 **각 풀에서 절반씩(1:1 계층 추출)** 뽑아 단부루 브릿지 라인의 에폭당 노출 확률을 기존 5.5%에서 **~22% 이상(4배)**으로 끌어올린다.
  3. **신규 Keep 프롬프트 오버샘플링 (`--keeps-weight 4`):**
     - `kept_store.json`에서 유입된 사용자 Keep 라인(`kept: True`)을 미세조정 에폭마다 `keeps_weight`(기본 4배)로 오버샘플링하여, 탐색 라운드에서 발굴된 신규 선호 태그가 모델의 주력 생성 분포(Nucleus)로 즉시 안착하도록 한다.

### 전략 5: 탐색 루프(`loop.py` / `explore_round.py`)의 공정 보상 및 `pair` 안전 필터
- **설계 의도:** `novel`(모델 문맥 기반 자율 탐색)과 `must`(강제 주입 탐색) 간의 선택 편향을 교정하고, 2인(`pair`) 장면에서 신체/손 구조 붕괴를 유발하는 무리한 강제 태그 주입을 예방한다.
- **구현 메커니즘:**
  - `gen.py`의 `set_novel(bonus, most=2, floor=1)`: `novel` 모드에서 첫 신규 태그를 고를 때 모델의 문맥 확률 순위를 따르되 최소 1개의 신규 태그가 포함되도록 지원하거나, `loop.py`의 `arm_stats`에서 각 탐색 팔이 **실제 신규 태그를 시도한 프롬프트 대비 Keep 성공률(Conditional Keep Efficiency)**과 전체 Keep률을 조화롭게 반영하도록 개선한다.
  - `explore_round.py`의 `must_pool`: 2인(`pair`) 캐스트의 강제 주입 풀(`pool["pair"]`)에서 손 부하(`hands`)를 추가로 소모하거나 1인 전용 동작과 충돌하기 쉬운 고위험 태그를 제외하여 `pair` 탐색의 Trash율을 억제한다.

---

## 3. `r6_argon` 학습 파이프라인 및 하이퍼파라미터 명세

| 항목 | 기존 `m3` / `r5` 설정 | **`r6_argon` 설정** | 변경 근거 |
| :--- | :--- | :--- | :--- |
| **모델 디렉터리** | `DATA/lm` (`lm_next` 스테이징) | `DATA/lm_r6_argon` (및 `--out` 지정 지원) | 기존 운영 모델(`lm`) 중단 없이 안전하게 병렬 학습 및 검증 |
| **단부루 브릿지** | `danbooru_bridge.json` (`PER_TAG=20`, `min=1`) | `danbooru_bridge_r6_argon.json` (`PER_TAG=60`, `MIN_CONTEXTS=15`, `KNOWN=0.80`) | 모든 단부루 신규 태그에 15~60개의 고밀도 브릿지 문맥 보장 |
| **의상 Step 정렬** | 단일 `step=4` 무작위 셔플 | `whole → top → bottom → outer → under → legwear → footwear → other` (Base → `#said`) | 상의 대체재(Paradigmatic)와 상·하의 공기재(Syntagmatic)의 완벽한 분리 |
| **Facet & Tree** | 부분 문자열 오분류 방치, `group:*` 미활용 | `step=0` 동작/가구/장신구 오염 제거 + `group:*` 7개 Step 매핑 | `armchair`, `adjusting hair`, `hairband` 등의 `her` 오염 차단 및 미분류 해소 |
| **Optimizer** | 전체 파라미터 단일 `AdamW(wd=0.05)` | Decoupled `AdamW`: `tok/pos/norm` `wd=0.0`, Transformer `wd=0.05` | 희귀/브릿지 태그 임베딩의 미등장 배치 가중치 소실(Weight Decay) 방지 |
| **사전학습 에폭** | `--pretrain-epochs 15` | `--pretrain-epochs 15` (`--given 0.3`) | 전체 코퍼스(폴더 + 라이브러리 + 고밀도 브릿지) 기반 초기 문맥 형성 |
| **미세조정 리플레이** | `--replay 0.0` (`m3`) / `0.1` (`lm_replay`, 단순 추출) | `--replay 0.2` (Stratified: `lib_pre` 50% + `extra` 50%) + `--keeps-weight 4` | 미세조정 중 브릿지 어휘 망각 방지 및 신규 Keep 프롬프트 학습 강화 |
| **조기 종료(Patience)** | `--patience 10`, `--epochs 300` | `--patience 10`, `--epochs 300`, `--device auto` | Held-out(5% 사용자 폴더) 손실 기준 최적 체크포인트(`best.pt`) 자동 보존 |

---

## 4. 검증 지표 및 실측 학습 결과 (Empirical Verification Results)

`r6_argon` 학습이 Epoch 131에서 조기 종료(최고 **Epoch 121**, Held-out Loss **3.081**, Perplexity **22**)로 완료되었으며, 기존 `m3` / `lm_replay` 대비 다음의 정량적 개선이 입증되었다.

### 4.1 일반화 성능 (Held-out Cross-Entropy Loss & Perplexity)

| 모델 | 최종 Best Epoch | Held-out Loss (사용자 폴더 5%) | Held-out Perplexity | 비고 |
| :--- | :---: | :---: | :---: | :--- |
| **`m3` (`r4`/`r5` base)** | 69 | 3.644 | 38 | 리플레이 미적용, 단일 `wearing` 스텝 |
| **`lm_replay` (`r5` replay)** | 19 | 3.552 | 35 | 단순 10% 리플레이 |
| **`r6_argon` (신규 운영 모델)** | **121** | **3.081** | **22** | **Perplexity 42.1% 감소 ($38 \to 22$)** |

### 4.2 계열 관계(Paradigmatic) vs 통합 관계(Syntagmatic) 분리 실측 비교

1. **임베딩 코사인 유사도 (`tok.weight`) 역전 해소:**

| 태그 쌍 | 관계 유형 | `r5` (`lm_replay`) | **`r6_argon`** | 변화 및 해석 |
| :--- | :--- | :---: | :---: | :--- |
| **`shirt` ↔ `sweater`** | **상의 대체재 (Paradigmatic)** | `+0.073` | **`+0.210`** | **+2.9배 상승** (동일 슬롯 대체재로 정렬) |
| **`shirt` ↔ `blouse`** | **상의 대체재 (Paradigmatic)** | `+0.104` | **`+0.183`** | **+1.8배 상승** |
| **`thighhighs` ↔ `pantyhose`** | **레그웨어 대체재 (Paradigmatic)** | `+0.181` | **`+0.209`** | 동일 슬롯 대체재 정렬 강화 |
| **`shirt` ↔ `pleated skirt`** | **상·하의 공기재 (Syntagmatic)** | `+0.140` | **`+0.031`** | **-78% 감소** (대체재와의 혼동 완전 해소) |
| **`sweater` ↔ `black skirt`** | **상·하의 공기재 (Syntagmatic)** | `+0.243` | **`+0.032`** | **-87% 감소** (상의↔하의 임베딩 분리 완료) |

2. **문맥 조건부 다음 토큰 확률 배율 (`[shirt, collared shirt]` 제시 직후 vs 미제시):**
   - **타 상의 기본 명사 억제 (Paradigmatic Mutual Exclusion):**
     - `shirt`: `7.02x` (`r5`) $\to$ **`0.01x`** (`r6_argon`, **99.9% 억제**)
     - `sweater`: `1.77x` (`r5`) $\to$ **`0.09x`** (`r6_argon`, **95% 억제**)
     - `blouse`: **`0.13x`**, `t-shirt`: **`0.21x`**, `camisole`: **`0.14x`**, `crop top`: **`0.10x`**
     - 즉, `scene.py`의 하드웨어 필터가 개입하기 전에 **언어모델 스스로 이미 상의가 결정되었음을 인지**하고 다른 상의 기본 명사들의 확률을 `0.01x~0.21x`로 낮춘다.
   - **후속 서브스텝(상의 수식어 → 소매 → 하의 → 아우터)의 자연스러운 활성화 (Syntagmatic Progression):**
     - 상의 수식어(`white shirt`): **8,416.9x**
     - 소매 디테일(`short sleeves`: **27.7x**, `long sleeves`: **6.4x**)
     - 하의 슬롯(`skirt`: **8.5x**, `pleated skirt`: **22.2x**, `miniskirt`: **2.5x**, `shorts`: **2.1x**)
     - 아우터 슬롯(`cardigan`: **14.5x**, `jacket`: **10.7x**)

### 4.3 단부루 브릿지 어휘의 문맥 정착도 (Top-5 최근접 이웃 동일 Tree Step 일치율)

| 출처 및 빈도 구간 | `r5` (`lm_replay`) 일치율 | **`r6_argon` 일치율** | 개선폭 |
| :--- | :---: | :---: | :---: |
| **단부루 브릿지 상단 (`>= 30` contexts)** | 32.9% (`== 20` 상한) | **58.2%** | **+25.3%p 향상** |
| **단부루 브릿지 중·하단 (`15..29` contexts)** | 26.0% (`5..19` 노이즈 바닥) | **55.8%** | **+29.8%p 향상 (2.1배)** |

