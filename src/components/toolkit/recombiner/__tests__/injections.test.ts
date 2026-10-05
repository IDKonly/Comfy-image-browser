import { describe, it, expect } from 'vitest';
import { rank, addTags } from '../injections';
import type { InjectionCandidate } from '../../../../store/types';

/**
 * Pins the one judgement this feature rests on: a tag on every prompt is not automatically an
 * injection. Measured on a real 19,871-prompt folder, all of these sat at 100%:
 *
 *   masterpiece      quality      0 posts     injected by a "Quality prompt" node
 *   (quasarcake)     unclassified 0 posts     a style trigger at x1.1 emphasis
 *   narrow waist     character    91k posts   injected by a node titled "background features"
 *   1girl            cast         6.0M posts  not injected — the library is solo characters
 *
 * Ranking them all as "injected" would quietly delete `1girl` from every output.
 */

const candidate = (over: Partial<InjectionCandidate> = {}): InjectionCandidate => ({
  tag: 'masterpiece',
  count: 19871,
  share: 1,
  component: 'quality',
  posts: 0,
  ...over,
});

describe('rank', () => {
  it('is certain about a quality word and unsure about a common danbooru tag', () => {
    const [first, last] = rank([
      candidate({ tag: '1girl', component: 'cast', posts: 6_008_644, share: 0.98 }),
      candidate({ tag: 'masterpiece' }),
    ]);
    expect(first.tag).toBe('masterpiece');
    expect(first.confidence).toBe('certain');
    expect(last.tag).toBe('1girl');
    expect(last.confidence).toBe('ambiguous');
  });

  it('flags a ubiquitous tag the dictionary has never heard of', () => {
    const [only] = rank([candidate({ tag: 'quasarcake', component: 'unclassified', posts: 0 })]);
    expect(only.confidence).toBe('likely');
    expect(only.why).toContain('trigger word');
  });

  it('flags a real but too-specific tag on every prompt', () => {
    // `narrow waist` is a genuine danbooru tag; being on 100% of prompts is the tell.
    const [only] = rank([candidate({ tag: 'narrow waist', component: 'character', posts: 91_000 })]);
    expect(only.confidence).toBe('likely');
    expect(only.why).toContain('91,000');
  });

  it('never calls a 6-million-post tag certain, however ubiquitous', () => {
    for (const component of ['cast', 'character', 'concept']) {
      const [only] = rank([candidate({ tag: 'long hair', component, posts: 4_900_000, share: 1 })]);
      expect(only.confidence).toBe('ambiguous');
    }
  });

  it('orders by confidence first and frequency second', () => {
    const order = rank([
      candidate({ tag: 'b-ambiguous', component: 'cast', posts: 5_000_000, share: 1 }),
      candidate({ tag: 'a-likely', component: 'concept', posts: 0, share: 0.9 }),
      candidate({ tag: 'c-likely', component: 'concept', posts: 0, share: 0.95 }),
    ]).map(r => r.tag);
    expect(order).toEqual(['c-likely', 'a-likely', 'b-ambiguous']);
  });
});

describe('addTags', () => {
  it('appends without duplicating what is already listed', () => {
    expect(addTags('simple background', ['masterpiece', 'simple background'])).toBe(
      'simple background, masterpiece'
    );
  });

  it('ignores case and stray whitespace when deciding what is already there', () => {
    expect(addTags('Simple Background', ['  simple background  '])).toBe('Simple Background');
  });

  it('accepts a list written with newlines and returns one written with commas', () => {
    expect(addTags('a\nb', ['c'])).toBe('a, b, c');
  });

  it('starts a list from nothing', () => {
    expect(addTags('', ['masterpiece'])).toBe('masterpiece');
    expect(addTags('   ', [])).toBe('');
  });
});
