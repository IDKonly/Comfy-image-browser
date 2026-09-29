import { describe, it, expect, beforeEach } from 'vitest';
import { useAppStore } from '../useAppStore';
import type { ImageInfo } from '../types';

const img = (i: number): ImageInfo => ({ path: `C:/out/${i}.png`, name: `${i}.png`, mtime: i, size: 1 });

describe('removeImages', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('drops the given indices, keeps the cursor on the same image, and shifts checks', () => {
    useAppStore.setState({ images: [0, 1, 2, 3, 4, 5].map(img), currentIndex: 4, checkedIndices: [1, 3, 5] });
    useAppStore.getState().removeImages([3, 1], 'trash');
    const s = useAppStore.getState();
    expect(s.images.map(i => i.name)).toEqual(['0.png', '2.png', '4.png', '5.png']);
    expect(s.images[s.currentIndex].name).toBe('4.png');
    expect(s.checkedIndices).toEqual([3]); // 5.png, now at 3
    // Undo restores in original order, at the original indices.
    expect(s.undoStack[0].originalImages.map(o => [o.index, o.info.name])).toEqual([[1, '1.png'], [3, '3.png']]);
  });

  it('moves the cursor to the first gap when the current image goes', () => {
    useAppStore.setState({ images: [0, 1, 2, 3].map(img), currentIndex: 2 });
    useAppStore.getState().removeImages([2, 3]);
    expect(useAppStore.getState().currentIndex).toBe(1);
  });

  it('stays linear for thousands out of a large folder', () => {
    const n = 50000;
    useAppStore.setState({ images: Array.from({ length: n }, (_, i) => img(i)), currentIndex: n - 1, checkedIndices: [] });
    const out = Array.from({ length: 5000 }, (_, i) => i * 10);
    const t = performance.now();
    useAppStore.getState().removeImages(out, 'keep');
    const ms = performance.now() - t;
    const s = useAppStore.getState();
    expect(s.images.length).toBe(n - out.length);
    expect(s.images[s.currentIndex].name).toBe(`${n - 1}.png`);
    expect(ms).toBeLessThan(250);
  });
});
