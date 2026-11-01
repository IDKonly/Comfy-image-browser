# r9 (Multi-LoRA & Machine Learning Failure Avoidance Blind Paired Validation Round)

## 1. 기획 배경 및 실험 목적

`r8` 요인 실험(2,022장) 및 오프라인 시뮬레이션 분석을 통해 다음과 같은 핵심 통찰과 사용자 피드백이 도출되었습니다:

1. **시각 역주입(Back-translation)의 노이즈 제거와 순수 단부루 베이스 분리:**
   - 시각 태거를 통한 역주입 데이터는 의도치 않은 저품질/상충 태그를 유입시키는 부작용이 있었습니다.
   - 단부루 순수 코퍼스로만 사전 학습된 깔끔한 베이스 모델 위에, 경험적으로 검증된 프롬프트인 `tag_screening`(TS)과 실제 사용자가 선택한 `keep` 데이터를 독립된 LoRA(Low-Rank Adaptation) 모듈로 분리하여 가중치를 조절하는 구조가 제안되었습니다.
2. **실패 원인(Toxic Combinations & Anatomical Collapse)의 머신러닝 학습 및 회피:**
   - 렌더링 실패(`_Trash`)의 원인은 방대하고 복잡한 태그 간 비선형 상호작용(Toxic Collisions, 페어 샷에서의 신체 융합/소실 등)에 기인합니다.
   - 이를 단순 규칙 기반이 아닌, 과거 라운드 전수 데이터(Trash, Pass, Keep)를 학습한 `FailurePreferenceCritic` (ML 분류기)을 통해 생성 및 후보 선별 단계에서 적극적으로 감지하고 회피(`-LoRA_fail` 가중치 역주입 및 Step-wise 패널티, 최종 8-Draft 다목적 선별)하도록 구현했습니다.
3. **사전 오프라인 비전 태거 검증 (`pixai-tagger-v1.0` vs `wd-eva02-large-v3`):**
   - 렌더링 없이 기존 `r1`~`r8`의 2,853장 이미지를 대상으로 진행한 5-Fold 교차 검증에서:
     - 단독(`solo`): `pixai-v1.0`이 ROC-AUC 0.954로 우수.
     - 2인(`pair`): `wd-eva02`가 ROC-AUC 0.840으로 `pixai-v1.0`(0.774) 대비 유의미하게 우수 ($\Delta = -0.066$).
     - 추론 속도: `wd-eva02`가 5.6배 빠름 (38 img/s vs 6.8 img/s).
     - 원인: `pair` 실패의 핵심 지표인 저확률($0.05 \le p \le 0.25$) 다중 태그 엔트로피를 `wd-eva02`가 정밀하게 포착함. 따라서 렌더링 후 판정 태거는 현행 `wd-eva02` 체제를 유지하기로 확정했습니다.
4. **오프라인 벤치마크 예측의 실제 렌더링 검증:**
   - 본 `r9` 라운드는 오프라인 프롬프트 시뮬레이션에서 도출된 핵심 예측치($\Delta_{\text{LoRA}}$의 문법 정상화, $\Delta_{\text{ML}}$의 페어 독성 충돌 70% 억제, `lora_keep`의 Solo Keep 우위 vs `lora_ts`의 Pair 건전성 우위)가 실제 사용자의 블라인드 분류에서도 재현되는지 확인하는 최종 실증 라운드입니다.

---

## 2. 4개 비교군(Arms) 및 합성 평가(Adaptive) 사양

모든 비교군은 동일한 시드 슬롯(Identical Seeds)에서 페어(Paired)로 생성되어 무작위 순서로 렌더링됩니다.

| 비교군 (Arm) | 베이스 모델 | LoRA 가중치 $(w_{\text{ts}}, w_{\text{keep}}, w_{\text{fail}})$ | ML 후보 선별기 (Step & Final) | 주요 설계 목적 |
|---|---|:---:|:---:|---|
| **`base`** | `lm_r6_argon` | 없음 (표준 단일 가중치) | 레거시 Risk (규칙 기반) | 기존 프로덕션 베이스라인 성능 유지력 검증 |
| **`lora_raw`** | `lm_lora_suite` (Danbooru Base) | $(0.3, 0.7, 0.0)$ | 레거시 Risk (ML 비적용) | 순수 Multi-LoRA 도입 효과 ($\Delta_{\text{LoRA}}$) 단독 검증 |
| **`lora_keep`** | `lm_lora_suite` (Danbooru Base) | $(0.3, 0.7, 0.6)$ | `FailurePreferenceML` (Keep 중심) | 실패 회피 + 사용자 선호 극대화 ($\Delta_{\text{ML}}$) 검증 |
| **`lora_ts`** | `lm_lora_suite` (Danbooru Base) | $(0.7, 0.3, 0.6)$ | `FailurePreferenceML` + 참신성 보너스 | TS 기반 구조적 건전성 및 창의적 탐색 극대화 |
| *(합성) `adaptive`* | 혼합 | Solo: `lora_keep` / Pair: `lora_ts` | 조건별 최적 선별 | Cast 특성에 맞춘 하이브리드 조합의 이론적 상한 검증 |

---

## 3. 오프라인 프롬프트 시뮬레이션 사전 예측치

오프라인 벤치마크(2,000 프롬프트)에서 관찰된 지표와 본 라운드 검증 가설은 다음과 같습니다:

1. **$\Delta_{\text{LoRA}}$ (구문 문법 안정화):**
   - 레거시 모델(`base`)에서 약 13.3%에 달하던 규칙/성별/문법 사후 강제 수정율(`Fixed%`)이 `lora_raw` 도입 시 **~2% 수준으로 급감**할 것으로 예측됩니다.
   - 단부루 베이스 모델의 방대한 자연어 코퍼스 이해로 인해 프롬프트 자체의 자연스러움이 상승합니다.
2. **$\Delta_{\text{ML}}$ (페어 독성 충돌 억제 및 Trash 절감):**
   - `lora_raw`는 페어 샷에서 학습된 Keep 태그 간의 무리한 결합으로 25건의 심각한 독성 충돌(Toxic Collisions)을 유발했으나, `lora_keep` 및 `lora_ts`는 이를 **1건 이하(96% 감소)**로 억제했습니다.
   - 실제 렌더링에서 `pair`의 Trash 비율이 `base` 및 `lora_raw` 대비 유의미하게 감소하고 Keep 비율이 동반 상승할 것으로 예측됩니다.
3. **`lora_keep` vs `lora_ts`의 역할 분담:**
   - `solo`: `lora_keep`이 높은 사용자 선호도 반영으로 Keep 승률에서 우위를 보일 것으로 예측 (예측 Keep% ~71.6% vs 67.2%).
   - `pair`: `lora_ts`가 높은 구조적 건전성(Plausibility ~46.7% vs 25.0%)과 충돌 회피력으로 페어 샷 안정성에서 우위를 보일 것으로 예측.

---

## 4. `r9` 블라인드 검증 라운드 구성

- **슬롯 수:** 300 슬롯 (Solo 150, Pair 150) $\times$ 4개 비교군(`base, lora_raw, lora_keep, lora_ts`) = **1,200장**
- **동일 시드 설계:** 슬롯 내 4개 비교군은 동일한 48-bit 정수 시드를 사용하여 이미지 구도와 캐릭터 기본 외형의 차이를 완전히 통제함.
- **일관성 검증용 복제본 (Zero-GPU Duplicates):**
  - 무작위 2% 확률로 선택된 18개 이미지.
  - 원본과 최소 **45슬롯(180장 이상)** 분리된 지점에 무작위 배치되어 동일 이미지에 대한 사용자의 평가 일관성(Repeat Consistency)을 측정.
- **역사적 앵커 (Historical Anchors):**
  - 이전 라운드(`r1`~`r8`)에서 사용자가 판정한 이미지 중 가장 경계선(Hardest 50:50, PicJudge 기준)에 위치했던 **60장**을 복사 배치하여 시점 간 선호도 표류(Temporal Preference Drift)를 측정.
- **총 이미지 수:** 약 **1,278장** (`E:\ComfyUI_windows_portable_nvidia\ComfyUI\output\auto screening\v3eval\r9`).
- **철저한 블라인드 보장:**
  - 모든 이미지 파일명은 `e<10자리 sha1>.png` 형태로 암호화되어 제공되며, 사용자는 UI 상에서 비교군 정보를 전혀 알 수 없음.

---

## 5. 사후 검증 지표 및 통계 검정 프로토콜 (`tools/v3/r9_round.py read`)

분류 완료 후 다음 지표를 통해 통계적 유의성을 검증합니다:

1. **주요 성과 지표:**
   - **Keep%:** 전체 생성물 중 사용자가 최종 보존(`_Keep`)한 비율.
   - **Trash%:** 결함, 붕괴 또는 비선호로 폐기(`_Trash`)된 비율.
   - **Plaus%:** 태그 간 물리적/문맥적 정합성 비율.
   - **NewTag% / NewPair%:** 신규 어휘 탐색율 및 참신한 조합 비율.
   - **Tox:** 렌더된 프롬프트의 독성 태그 쌍 합계 (`FailurePreferenceCritic`의 toxic pair 목록 기준, 3절 $\Delta_{\text{ML}}$ 예측 대조용; 오프라인 벤치마크는 cast당 60개, r9는 150개).
   - `Fixed%`는 사후 수정 전 원문이 payload에 저장되지 않아 렌더 결과로는 측정하지 않습니다.
2. **비교 가설 검정 (McNemar Exact Test, $p < 0.05$):**
   - 가설 1: $\Delta_{\text{LoRA}}$ (`lora_raw` vs `base`)
   - 가설 2: $\Delta_{\text{ML}}$ (`lora_keep` vs `lora_raw`)
   - 가설 3: `lora_keep` vs `lora_ts` (Solo 및 Pair별 성능 대조)
   - 가설 4: `adaptive` vs `base` (종합 최적화 달성 여부)
3. **신뢰도 지표:**
   - Duplicate Agreement (복제본 일치도, Keep/Pass/Trash 정확 일치 기준, 목표 $\ge 85\%$)
   - Anchor Agreement (과거 라운드 판정 일치도, 목표 $\ge 80\%$). 앵커는 과거 라운드에서 Trash vs Pass로만 선정되었으므로 Trash 축(Trash vs 비-Trash)으로 판정하며, 과거 Pass 앵커를 이번에 Keep한 경우도 일치로 셉니다.
