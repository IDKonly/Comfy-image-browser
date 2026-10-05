import { describe, it, expect } from 'vitest';
import { render, screen } from '@testing-library/react';
import { StageTraceView } from '../StageTraceView';
import type { RecombineEdit, StageTrace } from '../../../../store/types';

/**
 * The trace is the recombiner's only evidence that it did what it claims. These pin the two
 * things that would quietly destroy it: an edit kind the component does not recognise, and a
 * colour replacement that shows the tag it replaced without showing what it became.
 */

const edit = (over: Partial<RecombineEdit> = {}): RecombineEdit => ({
  op: 'drop',
  tag: 'red eyes',
  to: null,
  ruleId: 'occlusion.eyes',
  reason: 'Eyes that are shut cannot also be a colour.',
  ...over,
});

const stage = (name: string, edits: RecombineEdit[]): StageTrace => ({ stage: name, edits });

describe('StageTraceView', () => {
  it('names the rule for a conflict and the reason for everything else', () => {
    render(
      <StageTraceView
        stages={[
          stage('conflict', [edit()]),
          stage('swap', [edit({ op: 'add', tag: 'black hair', ruleId: 'swap', reason: 'drawn into the character slot' })]),
        ]}
      />
    );
    // A conflict edit is best identified by the rule, which is what you would switch off.
    expect(screen.getByText('occlusion.eyes')).toBeInTheDocument();
    // A swap has no rule to name, so the sentence carries it.
    expect(screen.getByText('drawn into the character slot')).toBeInTheDocument();
  });

  it('shows what a replaced tag became, not just that it changed', () => {
    render(
      <StageTraceView
        stages={[
          stage('recolour', [
            edit({ op: 'replace', tag: 'shirt', to: 'blue shirt', ruleId: 'colour', reason: 'analogous palette' }),
          ]),
        ]}
      />
    );
    expect(screen.getByText('blue shirt')).toBeInTheDocument();
    expect(screen.getByText('analogous palette')).toBeInTheDocument();
  });

  it('renders a decision that changed nothing, because it is still a decision', () => {
    render(
      <StageTraceView
        stages={[
          stage('recolour', [
            edit({ op: 'keep', tag: 'thighhighs', ruleId: 'colour', reason: 'no colour the dictionary knows — left bare' }),
          ]),
        ]}
      />
    );
    expect(screen.getByText('thighhighs')).toBeInTheDocument();
    expect(screen.getByText('no colour the dictionary knows — left bare')).toBeInTheDocument();
  });

  it('survives an edit kind it has never seen', () => {
    // A backend that grows a new op must not blank the whole trace.
    expect(() =>
      render(<StageTraceView stages={[stage('future', [edit({ op: 'reorder' as never })])]} />)
    ).not.toThrow();
    expect(screen.getByText('red eyes')).toBeInTheDocument();
  });

  it('says so plainly when a prompt needed no changes', () => {
    render(<StageTraceView stages={[stage('swap', []), stage('conflict', [])]} />);
    expect(screen.getByText(/came through as it was/)).toBeInTheDocument();
  });

  it('hides the stages that did nothing rather than listing empty headings', () => {
    render(<StageTraceView stages={[stage('swap', [edit({ op: 'add' })]), stage('conflict', [])]} />);
    expect(screen.getByText('Swapped')).toBeInTheDocument();
    expect(screen.queryByText('Resolved')).not.toBeInTheDocument();
  });
});
