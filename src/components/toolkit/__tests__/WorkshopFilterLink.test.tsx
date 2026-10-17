import { describe, it, expect, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import { workshopExclusions, withExtraTags, WorkshopFilterApplied, WorkshopFilterToggle } from '../WorkshopFilterLink';
import { DEFAULT_WORKSHOP_FILTER } from '../../../store/slices/workshopSlice';
import { useAppStore } from '../../../store/useAppStore';

describe('workshopExclusions', () => {
  it('takes the three lists, trimmed and without blanks or repeats', () => {
    const ex = workshopExclusions({
      ...DEFAULT_WORKSHOP_FILTER,
      exact_match: [' simple background ', '', 'simple background', 'watermark'],
      partial_match: ['text'],
      exceptions: [':|'],
    });
    expect(ex).toEqual({ tags: ['simple background', 'watermark'], words: ['text'], exceptions: [':|'] });
  });
});

describe('withExtraTags', () => {
  it('adds only what the list lacks, ignoring case', () => {
    expect(withExtraTags(['Glasses', 'hat'], ['glasses', 'watermark', 'watermark'])).toEqual(['Glasses', 'hat', 'watermark']);
  });
});

describe('Workshop filter rows', () => {
  beforeEach(() => {
    useAppStore.getState().setWorkshopFilter({
      ...DEFAULT_WORKSHOP_FILTER, exact_match: ['watermark', 'signature'], partial_match: ['text'],
    });
  });

  it('says what the applied filter holds, and lists it on request', () => {
    render(<WorkshopFilterApplied />);
    expect(screen.getByText(/2 tags · 1 word · 0 exceptions/)).toBeTruthy();
    fireEvent.click(screen.getByText('Show list'));
    expect(screen.getByText('watermark, signature')).toBeTruthy();
  });

  it('switches', () => {
    let on = false;
    const { rerender } = render(<WorkshopFilterToggle value={on} onToggle={() => { on = !on; }} hint="" />);
    fireEvent.click(screen.getByRole('switch'));
    rerender(<WorkshopFilterToggle value={on} onToggle={() => { on = !on; }} hint="" />);
    expect(screen.getByRole('switch').getAttribute('aria-checked')).toBe('true');
  });
});
