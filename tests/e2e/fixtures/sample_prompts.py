"""Deterministic prompts, tag rules, taxonomy presets, and recombine/NSFW fixtures.

100% Python 3.12 standard library.
"""

from __future__ import annotations

SFW_PROMPTS: tuple[str, ...] = (
    "1girl, solo, silver hair, blue eyes, starry sky, lantern, watercolor, masterpiece, best quality",
    "1boy, knight, armor, castle courtyard, sunset, dramatic lighting, oil painting",
    "landscape, snowy mountain, pine forest, aurora borealis, crisp air, ultra detailed",
    "cyberpunk street, neon rain, reflections, puddle, hologram, cinematic angle",
    "cozy cafe interior, steaming latte, rain on window, warm bokeh, slice of life",
    "mechanical clockwork owl, brass gears, velvet cushion, studio lighting, macro",
    "cherry blossom shrine, torii gate, spring breeze, petals, soft sunlight",
    "astronaut floating, nebula, distant earth, visor reflection, high contrast",
)

NSFW_PROMPTS: tuple[str, ...] = (
    "1girl, solo, nsfw, explicit, bedroom, soft lighting, masterpiece",
    "1girl, nude, bathhouse, steam, censored, warm tone",
    "2girls, lingerie, suggestive, boudoir, lace, soft focus",
)

UNICODE_PROMPTS: tuple[str, ...] = (
    "1girl, 별빛 밤하늘, 은발, 푸른 눈, 한복, 등불, 수채화 스타일",
    "사이버펑크 네온 거리, 빗방울, 반사광, 고품질 일러스트",
    "桜並木, 和服, 夕暮れ, 幻想的な光, 繊細な描写",
)

A1111_NEGATIVE_DEFAULT = (
    "lowres, bad anatomy, bad hands, text, error, missing fingers, extra digit, "
    "fewer digits, cropped, worst quality, low quality, normal quality, jpeg artifacts"
)

RARE_SIMILARITY_TAGS: tuple[str, ...] = (
    "bioluminescent_jellyfish",
    "astrolabe_compass",
    "stained_glass_cathedral",
    "obsidian_lantern",
    "origami_crane_swarm",
)

WORKSHOP_RULES: dict[str, object] = {
    "minCount": 2,
    "removeTags": ["masterpiece", "best quality", "highres"],
    "exemptTags": ["best quality"],
    "groupRules": [
        {"name": "lighting", "tags": ["dramatic lighting", "studio lighting", "soft sunlight"]},
        {"name": "hair", "tags": ["silver hair", "blonde hair", "black hair"]},
    ],
    "enabledExtraRules": ["dedupe_colors", "collapse_short_tokens"],
}

TAXONOMY_PRESETS: dict[str, object] = {
    "version": 2,
    "categories": [
        {
            "id": "subject",
            "label": "Subject",
            "rules": ["1girl", "1boy", "2girls", "solo"],
        },
        {
            "id": "lighting",
            "label": "Lighting",
            "rules": ["dramatic lighting", "studio lighting", "soft sunlight", "warm bokeh"],
        },
        {
            "id": "setting",
            "label": "Setting",
            "rules": ["starry sky", "cyberpunk street", "cherry blossom shrine", "castle courtyard"],
        },
    ],
    "variables": {
        "mood": ["serene", "melancholic", "vibrant"],
        "time": ["dawn", "twilight", "midnight"],
    },
    "waterfallTemplate": "{subject}, {setting}, {lighting}, {mood}, {time}",
}

RECOMBINE_INPUTS: dict[str, object] = {
    "basePrompt": "1girl, {hair}, {outfit}, {palette}, {setting}",
    "palettes": {
        "moonlit": ["silver", "indigo", "midnight blue"],
        "autumn": ["amber", "crimson", "ochre"],
    },
    "outfits": {
        "casual": ["oversized sweater", "pleated skirt", "ankle boots"],
        "formal": ["velvet gown", "silk gloves", "pearl earrings"],
    },
    "colourWords": ["silver", "blue", "crimson", "indigo", "amber"],
    "enabledExtraRules": ["swap_outfit", "harmonize_palette"],
}


def format_a1111_parameters(
    positive: str,
    *,
    negative: str = A1111_NEGATIVE_DEFAULT,
    steps: int = 28,
    sampler: str = "Euler a",
    cfg: float = 7.0,
    seed: int = 123456789,
    width: int = 832,
    height: int = 1216,
    model: str = "animagineXL_v31",
    enhanced_prompt: str = "",
) -> str:
    """Format an A1111 `parameters` metadata string matching metadata.rs parser expectations."""
    size_part = f"Size: {width}x{height}"
    if enhanced_prompt:
        tail = f"{size_part}, {enhanced_prompt}, Model: {model}"
    else:
        tail = f"{size_part}, Model: {model}"
    return (
        f"{positive}\n"
        f"Negative prompt: {negative}\n"
        f"Steps: {steps}, Sampler: {sampler}, CFG scale: {cfg}, Seed: {seed}, {tail}"
    )


def corpus_prompt_for_index(index: int, *, batch_size: int = 5) -> str:
    """Deterministic prompt with batch clusters + occasional rare/NSFW tags."""
    batch_idx = index // max(1, batch_size)
    base = SFW_PROMPTS[batch_idx % len(SFW_PROMPTS)]
    if index % 47 == 0:
        rare = RARE_SIMILARITY_TAGS[(index // 47) % len(RARE_SIMILARITY_TAGS)]
        return f"{base}, {rare}, batch_{batch_idx:04d}"
    if index % 29 == 0:
        return f"{NSFW_PROMPTS[batch_idx % len(NSFW_PROMPTS)]}, batch_{batch_idx:04d}"
    return f"{base}, batch_{batch_idx:04d}"
