import { describe, it, expect, beforeEach } from 'vitest';
import { useAppStore } from '../useAppStore';
import { positionIn, isInFolder } from '../slices/sessionSlice';
import type { ImageInfo } from '../types';

const list = (folder: string, names: string[]): ImageInfo[] =>
  names.map(name => ({ path: `${folder}/${name}`, name, mtime: 0, size: 1 }));

describe('Where each folder was left', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('comes back to the same image by path, even after new images arrived above it', () => {
    useAppStore.getState().rememberFolderPosition('E:/out/a', { path: 'E:/out/a/3.png', index: 2 });
    const now = list('E:/out/a', ['5.png', '4.png', '1.png', '2.png', '3.png']);
    expect(positionIn(useAppStore.getState().folderPositions, 'E:/out/a', now)).toBe(4);
  });

  it('matches folders and files whatever the slashes and case', () => {
    useAppStore.getState().rememberFolderPosition('E:\\Out\\A\\', { path: 'E:\\Out\\A\\2.png', index: 1 });
    const now = list('e:/out/a', ['1.png', '2.png']);
    expect(positionIn(useAppStore.getState().folderPositions, 'e:/out/a', now)).toBe(1);
  });

  it('lands near the old place when that image is gone, and on the first image for a new folder', () => {
    useAppStore.getState().rememberFolderPosition('E:/out/a', { path: 'E:/out/a/gone.png', index: 7 });
    const positions = useAppStore.getState().folderPositions;
    expect(positionIn(positions, 'E:/out/a', list('E:/out/a', ['1.png', '2.png', '3.png']))).toBe(2);
    expect(positionIn(positions, 'E:/out/b', list('E:/out/b', ['1.png', '2.png']))).toBe(0);
  });

  it('prefers the image on screen when it is in the new listing', () => {
    useAppStore.getState().rememberFolderPosition('E:/out/a', { path: 'E:/out/a/1.png', index: 0 });
    const now = list('E:/out/a', ['1.png', '2.png']);
    expect(positionIn(useAppStore.getState().folderPositions, 'E:/out/a', now, 'E:/out/a/2.png')).toBe(1);
  });

  it('is saved, and forgets the least recently left folders past 300', () => {
    const { rememberFolderPosition } = useAppStore.getState();
    for (let i = 0; i < 305; i++) rememberFolderPosition(`E:/f${i}`, { path: `E:/f${i}/x.png`, index: 0 });
    rememberFolderPosition('E:/f5', { path: 'E:/f5/y.png', index: 1 }); // left again: now the newest
    const keys = Object.keys(useAppStore.getState().folderPositions);
    expect(keys).toHaveLength(300);
    expect(keys).not.toContain('e:/f4');
    expect(keys).toContain('e:/f6');
    expect(keys[keys.length - 1]).toBe('e:/f5');
    const saved = JSON.parse(localStorage.getItem('comfy-image-browser-storage')!).state;
    expect(saved.folderPositions['e:/f5']).toEqual({ path: 'E:/f5/y.png', index: 1 });
  });

  it('tells which images belong to a folder', () => {
    expect(isInFolder('E:\\out\\a\\sub\\1.png', 'E:/out/a')).toBe(true);
    expect(isInFolder('E:/out/ab/1.png', 'E:/out/a')).toBe(false);
  });
});
