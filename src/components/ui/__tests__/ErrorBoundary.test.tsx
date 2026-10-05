import { render, screen, fireEvent } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { ErrorBoundary } from '../ErrorBoundary';

let explode = true;
const Panel = () => {
  if (explode) throw new Error('bad value');
  return <p>panel works</p>;
};

describe('ErrorBoundary', () => {
  // React logs the caught error; keep the test output readable.
  let spy: ReturnType<typeof vi.spyOn>;
  beforeEach(() => { explode = true; spy = vi.spyOn(console, 'error').mockImplementation(() => {}); });
  afterEach(() => spy.mockRestore());

  it('keeps a crash inside the panel and lets the user retry', () => {
    render(
      <div>
        <p>library</p>
        <ErrorBoundary name="Settings"><Panel /></ErrorBoundary>
      </div>
    );
    expect(screen.getByText('library')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('Settings stopped working');
    expect(screen.getByRole('alert')).toHaveTextContent('bad value');

    explode = false;
    fireEvent.click(screen.getByText('Try again'));
    expect(screen.getByText('panel works')).toBeInTheDocument();
  });

  it('offers to close the failed panel', () => {
    const onClose = vi.fn();
    render(<ErrorBoundary name="Workshop" onClose={onClose}><Panel /></ErrorBoundary>);
    fireEvent.click(screen.getByText('Close Workshop'));
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
