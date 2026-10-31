# r8 ($2^3$ Full Factorial Model & Round Design: Dataset $D \times$ Architecture $M \times$ Generation $G$)

## 1. 기획 배경 및 실험 목적

`r7` 블라인드 검증 라운드(2,062장)를 통해 `r6_argon`이 기존 `replay` 및 `m3` 대비 **Keep 비율을 20.6% → 31.5% (+53% 상대 향상, $p = 1.0 \times 10^{-6}$)**로 끌어올렸음을 통계적으로 입증했습니다. 그러나 동시에 다음의 구조적 한계가 관찰되었습니다.

1. **신규 어휘 탐색 폭의 축소 (`NewTag%` 0.5%):** 문맥 밀도를 15개 이상으로 강제하면서 신규 단부루 어휘가 393개로 축소되었고, 텍스트에 명시되지 않았으나 캔버스에 실제로 그려진 시각적 속성(Visual Grounding)이나 동일 시드에서의 선호/비선호 대조 정보가 학습에 반영되지 못했습니다.
2. **가중치 공유 및 전 단계 구조화 부재:** `wearing`(Step 4)에만 서브스텝 정렬이 적용되고 `camera`, `tpo`, `pose`, `face` 단계는 무작위 셔플이 남아 있었으며, 원자적(atomic) 태그 임베딩 구조로 인해 희귀/신규 복합 태그가 기본 명사(`shirt`, `skirt`) 및 수식어(`white`, `pleated`, `open`)의 표현력을 상속받지 못했습니다.
3. **생성 알고리즘의 순방향 편향 및 단일 목적 선택:** `<given>` 조건부 인필링 블록이 수동 필수 태그 지정 시에만 쓰이고 일반 생성에서는 휴면 상태였으며, 후보 선택기가 안전성(Defect/Trash 회피)과 장기 비율만 볼 뿐 사용자 취향(Keep 승률)과 창의적 시너지(Novel Pair sweet-spot)를 직접 최적화하지 않았습니다.

이를 해결하기 위해 **3개 축(각 3개 세부 기법, 총 9개 개선사항)**을 모두 구현하고, **$2^3$ 완전 요인 실험(Full Factorial Design: `base`, `D`, `M`, `G`, `DM`, `DG`, `MG`, `DMG`)**으로 개별 효과(Main Effect)와 상호작용 효과(Interaction Effect)를 엄밀하게 분리 검증합니다.

---

## 2. 3대 개선 축 및 9대 핵심 기법 상세

### 축 1: 능동적 데이터셋 확장 (`Factor D=1`, `tools/v3/dataset_r8.py`)
1. **D1.1 — 전체 Keep 통합 및 시각 기반 역번역 증강 (Visual Grounding Back-Translation):**
   - `r4`, `r5`, `20261017`, `r6_argon`, `r7`에서 사용자가 분류한 Keep 프롬프트 **2,843건**을 통합합니다.
   - SQLite `tagger` 테이블의 `wd-eva02-large-v3` 판독값(Keep 이미지 5,180장)을 역추적하여, 프롬프트 텍스트에는 없었으나 실제 이미지에 높은 확신도($p \ge 0.58$)로 구현된 비캐릭터 시각 태그(구도, 조명, 자세, 의상 상태 등)를 최대 3개까지 `Scene.fits()` 검증 후 역주입한 **1,200건**의 시각 접지(visually grounded) 학습 라인을 생성합니다 (`DATA/kept_store_r8.json`, 총 **4,043건**).
2. **D1.2 — 타겟 결핍 마이닝 및 반사실적 슬롯 치환 브릿지 합성 (Targeted Deficit Mining & Slot-Swap Synthesis):**
   - 사용자 Keep 핵심 어휘와 강하게 공기(co-occur)하는 단부루 유망 태그에 대해 문맥 수집 게이트를 적응적으로 개방하고, 문맥이 8~14개로 부족한 태그들은 사용자 Keep 템플릿의 동일 `(step, substep)` 슬롯에 `Scene.fits()` 검증을 거쳐 반사실적 슬롯 치환(Counterfactual Slot-Swap, **1,718건**)으로 최소 15개 문맥까지 보충합니다 (`DATA/danbooru_bridge_r8.json`, **12,792건**, 신규 어휘 **748개** — 720개 태그가 $\ge 15$개 문맥 확보).
3. **D1.3 — 동일 시드/캐릭터 대조 선호쌍 구축 (Contrastive Preference Pairs):**
   - `r1`~`r7` 동일 시드 슬롯에서 Keep을 받은 프롬프트($y^+$)와 Trash/Pass를 받은 프롬프트($y^-$)를 짝지어 DPO 대조 마진 학습용 선호쌍 데이터를 구축합니다 (`preference_pairs_r6.json` 2,392쌍, `preference_pairs_r8.json` 3,001쌍).

### 축 2: 인공지능 가중치 확장 및 스트럭쳐 개선 (`Factor M=1`, `tools/v3/lm.py` `GPT_R8`)
1. **M2.1 — 합성 인수분해 태그 임베딩 (Compositional Factorized Tag Embedding):**
   - 각 태그를 헤드 명사($e_{\text{head}}$), 수식어($e_{\text{mod1}}, e_{\text{mod2}}$), 구조적 슬롯($e_{\text{facet}}$)으로 분해하여 원자 임베딩과 결합합니다:
     $$e(t) = e_{\text{id}}(t) + \tanh(g_{\text{comp}}) \cdot \text{Proj}\big([e_{\text{head}}(t) \,;\, e_{\text{mod}}(t) \,;\, e_{\text{facet}}(t)]\big)$$
   - 출력 로짓 투영 시에도 합성 임베딩 행렬 $W_{\text{comp}}$를 공유하여 희귀/신규 태그가 헤드 명사와 슬롯의 문맥 결정 경계를 즉시 상속받습니다.
2. **M2.2 — 전 단계 서브스텝 정규 정렬 및 계층적 구조 위치 인코딩 + 백본 스케일업 (`384d, 6L, 6H`):**
   - `wear_substep` 철학을 확장한 `scene_substep(t, step, rating)`을 도입하여 `camera`(샷 거리 $\to$ 앵글 $\to$ 조명/심도), `tpo`(시간/실내외 $\to$ 장소 $\to$ 가구/소품), `doing/pose`(전신 자세 $\to$ 방향/다리 $\to$ 팔/손 동작 $\to$ 시선), `face`(감정 $\to$ 눈 $\to$ 입), `act`(주 행위 $\to$ 체위 $\to$ 보조 접촉) 전 단계의 줄일 수 없는 순서 엔트로피를 제거합니다.
   - 위치 임베딩에 구조적 슬롯 임베딩 `struct_emb(facet_id)`를 더하고 백본을 `6 layers, 384 dim, 6 heads`(1,685만 파라미터)로 확장합니다.
3. **M2.3 — 듀얼 헤드 선호도 어댑터 및 DPO 대조 마진 손실 (Dual-Head Preference Adapter & DPO Loss):**
   - 세계 지식 로짓 $z_{\text{base}}$ 위에 저랭크 선호도 잔차 어댑터 $\Delta z_{\text{pref}}$를 결합하고, 파인튜닝 단계에서 교차 엔트로피 손실과 함께 대조 선호쌍 $(y^+, y^-)$에 대한 DPO 마진 손실을 공동 학습합니다:
     $$\mathcal{L}_{\text{DPO}} = -\log \sigma\Big(\beta \big(\overline{\log P_\theta(y^+ \mid \text{plan})} - \overline{\log P_\theta(y^- \mid \text{plan})} - \gamma\big)\Big)$$

### 축 3: 프롬프트 생성 방법론 및 알고리즘 개선 (`Factor G=1`, `tools/v3/gen.py` & `produce.py`)
1. **G3.1 — 앵커 우선 양방향 씬 플래닝 (Anchor-First Bidirectional Scene Planning):**
   - 생성 시작 시 사용자 Keep 말뭉치에서 높은 양의 PMI를 갖는 `(핵심 의상, 핵심 포즈/배경)` 시너지 앵커 쌍을 먼저 샘플링하여 `<given> ... </given>` 블록에 배치함으로써, 앞 단계(`camera`, `tpo`, `pose`)가 뒤 단계의 핵심 의상/행동을 미리 알고 일관된 장면을 구성하게 합니다.
2. **G3.2 — 시맨틱 피벗 샘플링 및 서브스텝 최근성 쿨링 (Semantic Pivot Sampling):**
   - 동일 `(rating, step, substep)` 슬롯 내에서 문맥 확률 상위권이면서 합성 임베딩 코사인 유사도가 $0.25 \le \cos \le 0.72$인 시맨틱 이웃(semantic sibling) 태그로 확률적 피벗을 수행하여, 문맥 적합성을 해치지 않으면서 참신한 대체 조합을 발굴합니다.
3. **G3.3 — 12-Draft 삼중 목적 선택기 (Tri-Objective Candidate Selector):**
   - 12개의 후보 초안을 생성한 뒤 **(1) 안전성(Defect/Trash 리스크 회피) + (2) 경험적 Keep 취향 로그오즈(Taste Log-Odds) + (3) 창의적 시너지(Novel Pair 8~38% 스위트스팟 및 브릿지 어휘 보너스) + (4) 장기 분포 유지(Dual Price)**를 결합한 삼중 목적 함수로 최종 프롬프트를 선택합니다.

---

## 3. $2^3$ 요인 실험 매트릭스 및 4개 모델 학습 결과 (순서 손실 $H_{\text{perm}}$ 보정 포함)

| 체크포인트 | 요인 $(D, M)$ | 어휘 수 (Vocab) | 코퍼스 라인 수 | Best Epoch | Raw Held-out NLL (PPL) | 줄일 수 없는 순서 손실 ($H_{\text{perm}}$) | **순수 의미 손실 (Net NLL / Net PPL)** | 구동하는 비교군 (Arms) |
|---|:---:|---:|---:|---:|---:|---:|---:|---|
| **`lm_r6_argon`** | $(0, 0)$ | 11,059 | 54,726 | 121 | 3.081 (21.8) | 0.728 | **2.354 (10.52)** | `base` (000), `G` (001) |
| **`lm_r8_D`** | $(1, 0)$ | 11,687 | 60,773 | 135 | 3.128 (22.8) | 0.722 | **2.407 (11.10)** | `D` (100), `DG` (101) |
| **`lm_r8_M`** | $(0, 1)$ | 11,059 | 54,726 | 28 | 2.916 (18.5) | 0.612 | **2.304 (10.02)** | `M` (010), `MG` (011) |
| **`lm_r8_DM`** | $(1, 1)$ | 11,687 | 60,773 | 45 | **2.904 (18.3)** | 0.604 | **2.300 (9.98)** | `DM` (110), `DMG` (111) |

### 핵심 관찰 ($D \times M$ 상호작용):
- **$M=1$ 구조 개선의 순수 의미 손실 감소:** 전 단계 서브스텝 고정으로 감소한 순서 엔트로피($H_{\text{perm}}: 0.728 \to 0.612$, $\Delta = -0.116$)를 **완전히 차감하고도**, 동일 데이터셋($D=0$)에서 순수 의미 손실(Net NLL)이 `2.354` → `2.304`로 감소했습니다.
- **$D \times M$ 양의 시너지:** 소형 원자 임베딩 모델($M=0$)에서는 어휘를 11,059개 → 11,687개(+628개)로 늘리고 시각 역번역 데이터를 추가($D=1$)했을 때 용량 한계로 Net NLL이 소폭 상승(`2.354 → 2.407`)했으나, 합성 인수분해 임베딩과 확장 백본을 갖춘 $M=1$(`lm_r8_DM`)에서는 확장된 어휘가 기존 헤드 명사/수식어 가중치를 공유하면서 오히려 전체 모델 중 가장 낮은 순수 의미 손실(**Net NLL `2.300`, Net PPL `9.98`**)을 달성했습니다.

---

## 4. `r8` 블라인드 검증 라운드 설계 (`tools/v3/r8_round.py`)
- **슬롯 수:** 240 슬롯 (Solo 120, Pair 120) $\times$ 8개 비교군(`base, D, M, G, DM, DG, MG, DMG`) = **1,920장** (동일 슬롯 내 8개 비교군은 완벽히 동일한 시드 사용 및 큐 순서 무작위 셔플)
- **일관성 검증용 복제본 & 기준점:** 최소 45슬롯(360장 이상) 이격된 Zero-GPU 파일 복사 복제본 **42장** + 과거 라운드 앵커 **60장** 포함 총 **2,022장** (`E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\auto screening\v3eval\r8`)
- **기획된 프롬프트 사전 분포 (240 슬롯 기준):**

| 비교군 (Arm) | $(D, M, G)$ | 프롬프트 수 ($N$) | 평균 태그 수 | 신규 태그 포함 비율 (`NewTag%`) | 고유 신규 태그 수 | 신규 조합 비율 (`NewPair%`) |
|---|:---:|---:|---:|---:|---:|---:|
| **`base`** | `(0, 0, 0)` | 240 | 26.3 | 1.7% | 5 | 5.7% |
| **`D`** | `(1, 0, 0)` | 240 | 26.0 | 1.2% | 3 | 6.1% |
| **`M`** | `(0, 1, 0)` | 240 | 25.9 | 2.1% | 4 | 6.7% |
| **`G`** | `(0, 0, 1)` | 240 | 26.3 | 12.5% | 34 | 15.3% |
| **`DM`** | `(1, 1, 0)` | 240 | 26.5 | 2.5% | 5 | 5.6% |
| **`DG`** | `(1, 0, 1)` | 240 | 26.6 | 13.3% | 35 | 15.0% |
| **`MG`** | `(0, 1, 1)` | 240 | 26.6 | 12.1% | 35 | 15.8% |
| **`DMG`** | `(1, 1, 1)` | 240 | 26.7 | 7.5% | 20 | 15.7% |

- **사후 분석 (`python -m v3.r8_round read`):**
  1. 8개 비교군별 Keep%, Trash%, NewTag%, NewPair%, Keep|NewTag%, NewPair|Kept%
  2. `base` 및 `DMG` 대비 쌍대 McNemar 정확 검정
  3. Yates 알고리즘 기반 **$2^3$ 요인 주효과($\Delta_D, \Delta_M, \Delta_G$) 및 2차/3차 상호작용 효과($\Delta_{D \times M}, \Delta_{D \times G}, \Delta_{M \times G}, \Delta_{D \times M \times G}$) 정량 분석**
