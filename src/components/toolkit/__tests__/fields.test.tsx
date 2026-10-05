import { render, screen, fireEvent } from '@testing-library/react';
import { describe, it, expect, vi } from 'vitest';
import { SliderField } from '../fields';

describe('SliderField', () => {
  it('gives a long range a box to type the exact value into', () => {
    const onChange = vi.fn();
    render(<SliderField label="Count" value={20} min={1} max={2000} step={1} onChange={onChange} />);
    const box = screen.getByLabelText('Count value') as HTMLInputElement;
    fireEvent.change(box, { target: { value: '37' } });
    expect(onChange).not.toHaveBeenCalled();            // nothing applied mid-typing
    fireEvent.blur(box);
    expect(onChange).toHaveBeenLastCalledWith(37);
  });

  it('clamps a typed value to the range and ignores junk', () => {
    const onChange = vi.fn();
    render(<SliderField label="Count" value={20} min={1} max={2000} step={1} onChange={onChange} />);
    const box = screen.getByLabelText('Count value') as HTMLInputElement;
    fireEvent.change(box, { target: { value: '99999' } });
    fireEvent.blur(box);
    expect(onChange).toHaveBeenLastCalledWith(2000);
    onChange.mockClear();
    fireEvent.change(box, { target: { value: '' } });
    fireEvent.blur(box);
    expect(onChange).not.toHaveBeenCalled();
    expect(box.value).toBe('20');
  });

  it('keeps the plain readout for short ranges and custom formats', () => {
    render(<SliderField label="Bundle width" value={8} min={1} max={30} step={1} onChange={() => {}} format={n => `k=${n}`} />);
    expect(screen.queryByLabelText('Bundle width value')).toBeNull();
    expect(screen.getByText('k=8')).toBeInTheDocument();
  });
});
