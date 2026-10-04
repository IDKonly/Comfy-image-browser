import { describe, it, expect, beforeEach } from 'vitest';
import { useAppStore } from '../useAppStore';
import type { ImageInfo } from '../types';

const img = (i: number): ImageInfo => ({ path: `C:/out/${i}.png`, name: `${i}.png`, mtime: i, size: 1 });

describe('checks follow their images', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('re-maps checks by path through a new listing in Single view, not only in Peaking', () => {
    useAppStore.setState({ viewMode: 'Single', images: [1, 2, 3].map(img), checkedIndices: [1] });
    // a new render lands at the top of a newest-first listing
    useAppStore.getState().setImages([0, 1, 2, 3].map(img));
    const s = useAppStore.getState();
    expect(s.checkedIndices.map(i => s.images[i].name)).toEqual(['2.png']);
  });

  it('drops checks whose images left the listing', () => {
    useAppStore.setState({ viewMode: 'Batch', images: [1, 2, 3].map(img), checkedIndices: [0, 2] });
    useAppStore.getState().setImages([1, 2].map(img));
    const s = useAppStore.getState();
    expect(s.checkedIndices.map(i => s.images[i].name)).toEqual(['1.png']);
  });
});

describe('undo across a reload', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('keeps the undo history when the same folder is set again (reload)', () => {
    useAppStore.getState().setFolderPath('C:/out');
    useAppStore.setState({ images: [0, 1, 2].map(img), currentIndex: 1 });
    useAppStore.getState().removeImages([1], 'trash');
    useAppStore.getState().setFolderPath('C:/out');
    expect(useAppStore.getState().undoStack).toHaveLength(1);
  });

  it('clears undo history and checks when moving to another folder', () => {
    useAppStore.getState().setFolderPath('C:/out');
    useAppStore.setState({ images: [0, 1, 2].map(img), currentIndex: 1, checkedIndices: [0] });
    useAppStore.getState().removeImages([1], 'trash');
    useAppStore.getState().setFolderPath('C:/other');
    const s = useAppStore.getState();
    expect(s.undoStack).toHaveLength(0);
    expect(s.checkedIndices).toEqual([]);
  });

  it('does not list an image twice when undo re-inserts one already listed', () => {
    useAppStore.setState({ images: [0, 1, 2].map(img) });
    useAppStore.getState().insertImage(img(1), 1);
    expect(useAppStore.getState().images.map(i => i.name)).toEqual(['0.png', '1.png', '2.png']);
    useAppStore.getState().insertImage(img(5), 1);
    expect(useAppStore.getState().images.map(i => i.name)).toEqual(['0.png', '5.png', '1.png', '2.png']);
  });
});
