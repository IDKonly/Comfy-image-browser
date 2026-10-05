import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { RulesList } from '../RulesList';
import type { ConflictRuleInfo } from '../../../../store/types';

/**
 * Pins how a rule's *evidence* is presented.
 *
 * This is the part of the UI that must not flatten. Occlusion rules are hand-established
 * judgements about how the model behaves; exclusivity rules were checked against two corpora
 * and agreed on both. Showing them identically would invite the user to trust the weaker ones
 * as much as the stronger, and to delete the curated ones as unsupported when the corpus
 * simply cannot speak to them.
 */

const rule = (over: Partial<ConflictRuleInfo> = {}): ConflictRuleInfo => ({
  id: 'occlusion.eyes',
  kind: 'occlusion',
  evidence: { kind: 'curated' },
  note: 'Eyes that are shut cannot also be a colour.',
  action: 'drop any <colour> eyes',
  offByDefault: false,
  ...over,
});

describe('RulesList', () => {
  it('says which rules were measured and which were judged', () => {
    render(
      <RulesList
        rules={[
          rule(),
          rule({
            id: 'exclusivity.pose',
            kind: 'exclusivity',
            evidence: { kind: 'measured', raw: 0.02, keep: 0.04 },
          }),
        ]}
        disabled={[]}
        enabledExtra={[]}
        onToggle={() => {}}
      />
    );
    expect(screen.getByText('curated')).toBeInTheDocument();
    expect(screen.getByText('measured 0.02 / 0.04')).toBeInTheDocument();
  });

  it('keeps a contradicted rule visible, off, with its numbers', () => {
    render(
      <RulesList
        rules={[
          rule({
            id: 'occlusion.sunglasses',
            evidence: { kind: 'contradicted', raw: 1.14, keep: 0.94 },
            offByDefault: true,
          }),
        ]}
        disabled={[]}
        enabledExtra={[]}
        onToggle={() => {}}
      />
    );
    // Present rather than hidden — the finding is worth keeping.
    expect(screen.getByText('occlusion.sunglasses')).toBeInTheDocument();
    expect(screen.getByText('rejected 1.14 / 0.94')).toBeInTheDocument();
    // ...and off, because `offByDefault` is not in `enabledExtra`.
    expect(screen.getByRole('switch', { name: 'occlusion.sunglasses' })).toHaveAttribute(
      'aria-checked',
      'false'
    );
  });

  it('shows benchmark evidence as failure rates, and marks a rule that changed nothing', () => {
    render(
      <RulesList
        rules={[
          rule({ evidence: { kind: 'rendered', conflict: 0.36, resolved: 0, pairs: 39 } }),
          rule({
            id: 'framing.from-behind',
            kind: 'framing',
            evidence: { kind: 'rendered', conflict: 0.05, resolved: 0.05, pairs: 20 },
            offByDefault: true,
          }),
        ]}
        disabled={[]}
        enabledExtra={[]}
        onToggle={() => {}}
      />
    );
    const supported = screen.getByText('rendered 36% → 0%');
    const rejected = screen.getByText('rendered 5% → 5%');
    expect(supported.className).toContain('sky');
    expect(rejected.className).toContain('red');
    expect(rejected.getAttribute('title')).toContain('No measurable difference');
  });

  it('reads a rule that ships off from enabledExtra, not from disabled', async () => {
    const onToggle = vi.fn();
    const shipped = rule({ id: 'occlusion.sunglasses', offByDefault: true });
    const { rerender } = render(
      <RulesList rules={[shipped]} disabled={[]} enabledExtra={['occlusion.sunglasses']} onToggle={onToggle} />
    );
    expect(screen.getByRole('switch', { name: 'occlusion.sunglasses' })).toHaveAttribute(
      'aria-checked',
      'true'
    );

    // A normal rule uses the opposite list, so the two must not be confused.
    rerender(
      <RulesList
        rules={[rule({ id: 'cast.count' })]}
        disabled={['cast.count']}
        enabledExtra={[]}
        onToggle={onToggle}
      />
    );
    expect(screen.getByRole('switch', { name: 'cast.count' })).toHaveAttribute(
      'aria-checked',
      'false'
    );

    await userEvent.click(screen.getByRole('switch', { name: 'cast.count' }));
    expect(onToggle).toHaveBeenCalledWith(expect.objectContaining({ id: 'cast.count' }), true);
  });

  it('groups rules so occlusion is read before framing', () => {
    render(
      <RulesList
        rules={[rule({ id: 'framing.shot', kind: 'framing' }), rule()]}
        disabled={[]}
        enabledExtra={[]}
        onToggle={() => {}}
      />
    );
    const text = document.body.textContent ?? '';
    expect(text.indexOf('occlusion')).toBeLessThan(text.indexOf('framing'));
  });

  it('shows what the rule does as well as why', () => {
    render(<RulesList rules={[rule()]} disabled={[]} enabledExtra={[]} onToggle={() => {}} />);
    expect(screen.getByText('drop any <colour> eyes')).toBeInTheDocument();
    expect(screen.getByText('Eyes that are shut cannot also be a colour.')).toBeInTheDocument();
  });
});
