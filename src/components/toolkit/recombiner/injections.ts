import type { InjectionCandidate } from '../../../store/types';

/**
 * Telling a workflow's injected block from a library's natural habits.
 *
 * Both look identical by frequency alone. In one real folder these all sat at 100%:
 *
 * ```text
 *   masterpiece        quality    posts 0        injected by a "Quality prompt" node
 *   (quasarcake)       unclassif. posts 0        a style trigger, x1.1 emphasis
 *   narrow waist       character  posts 91k      injected by a node titled "background features"
 *   1girl              cast       posts 6.0M     not injected — every picture has one girl in it
 *   long hair          character  posts 4.9M     not injected — one recurring character
 * ```
 *
 * Frequency cannot separate those, so this ranks by how *suspicious* each one is instead and
 * leaves the decision to the reader. Two signals carry it:
 *
 * - **The dictionary has never heard of it.** A tag on every prompt with no danbooru row is
 *   almost always a trigger word or a booster.
 * - **It is a quality tag.** Those are injected by definition.
 *
 * A common danbooru tag on every prompt is the ambiguous case — it might be an injection, it
 * might be what the library is *about* — so it ranks lowest and carries a warning.
 */

export type Confidence = 'certain' | 'likely' | 'ambiguous';

export interface RankedInjection extends InjectionCandidate {
  confidence: Confidence;
  why: string;
}

/** Components whose tags are injected by their nature rather than chosen per picture. */
const ALWAYS_INJECTED = new Set(['quality']);

/** Above this, a danbooru tag is established enough that ubiquity may just be the subject. */
const COMMON_POSTS = 100_000;

export function rank(candidates: InjectionCandidate[]): RankedInjection[] {
  const scored = candidates.map((c): RankedInjection => {
    if (ALWAYS_INJECTED.has(c.component)) {
      return {
        ...c,
        confidence: 'certain',
        why: 'a quality or style word — injected by definition, never describes the picture',
      };
    }
    if (c.posts === 0) {
      return {
        ...c,
        confidence: 'likely',
        why: 'on nearly every prompt and unknown to danbooru — the shape of a trigger word',
      };
    }
    if (c.posts < COMMON_POSTS) {
      return {
        ...c,
        confidence: 'likely',
        why: `on nearly every prompt but only ${c.posts.toLocaleString()} posts — too specific to be a coincidence`,
      };
    }
    return {
      ...c,
      confidence: 'ambiguous',
      why: 'a common danbooru tag — this may simply be what your library is about',
    };
  });

  const order: Record<Confidence, number> = { certain: 0, likely: 1, ambiguous: 2 };
  return scored.sort(
    (a, b) =>
      order[a.confidence] - order[b.confidence] ||
      b.share - a.share ||
      a.tag.localeCompare(b.tag)
  );
}

/**
 * Merge picks into the existing list without duplicating or reordering what is already there.
 *
 * Comma-separated because that is how every other tag list in the app is written, and because
 * it round-trips through the same `splitCommaOrNewline` the backend arguments use.
 */
export function addTags(existing: string, tags: string[]): string {
  const current = existing
    .split(/[,\n]/)
    .map(t => t.trim())
    .filter(Boolean);
  const seen = new Set(current.map(t => t.toLowerCase()));
  for (const tag of tags) {
    const clean = tag.trim();
    if (clean && !seen.has(clean.toLowerCase())) {
      current.push(clean);
      seen.add(clean.toLowerCase());
    }
  }
  return current.join(', ');
}
