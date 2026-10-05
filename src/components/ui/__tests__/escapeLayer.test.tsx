import { render, fireEvent } from '@testing-library/react';
import { describe, it, expect, vi } from 'vitest';
import { useEscapeLayer, isTypingTarget, isTextEntry } from '../escapeLayer';

const Layer = ({ onEscape, active = true }: { onEscape: () => void; active?: boolean }) => {
  useEscapeLayer(onEscape, active);
  return null;
};

describe('useEscapeLayer', () => {
  it('hands Escape to the newest layer only', () => {
    const below = vi.fn();
    const above = vi.fn();
    const { rerender } = render(<><Layer onEscape={below} /></>);
    rerender(<><Layer onEscape={below} /><Layer onEscape={above} /></>);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(above).toHaveBeenCalledTimes(1);
    expect(below).not.toHaveBeenCalled();

    // once the top one closes, the one below gets the next Escape
    rerender(<><Layer onEscape={below} /></>);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(below).toHaveBeenCalledTimes(1);
  });

  it('ignores inactive layers and other keys', () => {
    const below = vi.fn();
    const closed = vi.fn();
    render(<><Layer onEscape={below} /><Layer onEscape={closed} active={false} /></>);
    fireEvent.keyDown(window, { key: 'Enter' });
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(closed).not.toHaveBeenCalled();
    expect(below).toHaveBeenCalledTimes(1);
  });
});

describe('isTypingTarget', () => {
  it('counts text fields, lists and sliders, not pressable inputs', () => {
    const el = (html: string) => { const d = document.createElement('div'); d.innerHTML = html; return d.firstElementChild; };
    expect(isTypingTarget(el('<input type="text">'))).toBe(true);
    expect(isTypingTarget(el('<input>'))).toBe(true);
    expect(isTypingTarget(el('<input type="number">'))).toBe(true);
    expect(isTypingTarget(el('<input type="range">'))).toBe(true);
    expect(isTypingTarget(el('<textarea></textarea>'))).toBe(true);
    expect(isTypingTarget(el('<select></select>'))).toBe(true);
    expect(isTypingTarget(el('<input type="checkbox">'))).toBe(false);
    expect(isTypingTarget(el('<button></button>'))).toBe(false);
    expect(isTypingTarget(null)).toBe(false);
  });

  it('lets Escape through from lists and sliders, but not from text fields', () => {
    const el = (html: string) => { const d = document.createElement('div'); d.innerHTML = html; return d.firstElementChild; };
    expect(isTextEntry(el('<input type="text">'))).toBe(true);
    expect(isTextEntry(el('<textarea></textarea>'))).toBe(true);
    expect(isTextEntry(el('<select></select>'))).toBe(false);
    expect(isTextEntry(el('<input type="range">'))).toBe(false);
    expect(isTextEntry(el('<input type="checkbox">'))).toBe(false);
    expect(isTextEntry(null)).toBe(false);
  });
});
