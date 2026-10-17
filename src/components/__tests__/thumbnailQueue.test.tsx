import { act, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

// Every backend request is held open until the test settles it, so the queue's order is visible.
const backend = vi.hoisted(() => ({
  calls: [] as { path: string; size: number; resolve: (file: string) => void; reject: (e: unknown) => void }[],
}));

vi.mock('../../api', () => ({
  api: {
    getThumbnail: (path: string, size: number) =>
      new Promise<string>((resolve, reject) => { backend.calls.push({ path, size, resolve, reject }); }),
  },
  assetSrc: (path: string, t?: number) => `asset://${path}${t ? `?t=${t}` : ''}`,
}));

/** A fresh queue per test: its state lives in the module. */
const load = () => import('../Thumbnail');
const flush = async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); };
const started = () => backend.calls.map(c => `${c.path}@${c.size}`);

/** Occupy every slot below `main`, so the next background request has to wait in line. */
const fillBackground = (q: Awaited<ReturnType<typeof load>>) => {
  for (let i = 0; i < 6; i++) q.scheduleThumbnailGeneration(`/fill${i}.png`, 'visible').catch(() => {});
  expect(backend.calls).toHaveLength(6);
};

beforeEach(() => {
  backend.calls.length = 0;
  vi.resetModules();
});

describe('thumbnail queue', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it('keeps a shared request alive until the last view lets go of it', async () => {
    const q = await load();
    fillBackground(q);
    const a = q.acquireThumbnail('/x.png', 512, 'visible');
    const b = q.acquireThumbnail('/x.png', 512, 'visible');
    const outcomeA = a.promise.then(() => 'ok', e => e);

    a.release();
    backend.calls[0].resolve('/cache/fill0.jpg');
    await flush();
    expect(started()).toContain('/x.png@512');
    backend.calls.find(c => c.path === '/x.png')!.resolve('/cache/x.jpg');
    await expect(b.promise).resolves.toBe('/cache/x.jpg');
    // The view that let go still settles normally: the request it shared went on to run.
    await expect(outcomeA).resolves.toBe('ok');
  });

  it('drops a waiting request once nothing needs it, without asking the backend', async () => {
    const q = await load();
    fillBackground(q);
    const a = q.acquireThumbnail('/x.png', 512, 'visible');
    a.release();
    await expect(a.promise).rejects.toBeInstanceOf(q.ThumbnailCancelled);

    backend.calls.forEach(c => c.resolve('/cache/f.jpg'));
    await flush();
    expect(started()).not.toContain('/x.png@512');
  });

  it('never cancels another size of the same image', async () => {
    const q = await load();
    fillBackground(q);
    const grid = q.acquireThumbnail('/x.png', 512, 'visible');
    const preview = q.acquireThumbnail('/x.png', 1024, 'visible');
    grid.release();
    await expect(grid.promise).rejects.toBeInstanceOf(q.ThumbnailCancelled);

    backend.calls[0].resolve('/cache/f.jpg');
    await flush();
    expect(started()).toContain('/x.png@1024');
    backend.calls.find(c => c.size === 1024)!.resolve('/cache/x1024.jpg');
    await expect(preview.promise).resolves.toBe('/cache/x1024.jpg');
  });

  it('starts the image on screen ahead of tiles and guesses', async () => {
    const q = await load();
    fillBackground(q);
    q.scheduleThumbnailGeneration('/guess.png', 'prefetch').catch(() => {});
    q.acquireThumbnail('/tile.png', 512, 'visible');
    q.acquireThumbnail('/main.png', 1024, 'main');
    // The background is full, but `main` has slots of its own.
    expect(started()).toContain('/main.png@1024');

    backend.calls[0].resolve('/cache/f.jpg');
    await flush();
    expect(started().indexOf('/tile.png@512')).toBeGreaterThan(-1);
    expect(started()).not.toContain('/guess.png@512');
  });

  it('drops unheld guesses on an image change and holds the rest back until it settles', async () => {
    const q = await load();
    fillBackground(q);
    const loose = q.scheduleThumbnailGeneration('/loose.png', 'prefetch');
    const held = q.acquireThumbnail('/held.png', 512, 'prefetch');

    q.notifyMainImageChange();
    await expect(loose).rejects.toBeInstanceOf(q.ThumbnailCancelled);

    backend.calls[0].resolve('/cache/f.jpg');
    await flush();
    expect(started()).not.toContain('/held.png@512');

    await vi.advanceTimersByTimeAsync(400);
    expect(started()).toContain('/held.png@512');
    held.release();
  });

  it('restarts the hold when the image changes again, instead of ending it early', async () => {
    const q = await load();
    fillBackground(q);
    q.acquireThumbnail('/held.png', 512, 'prefetch');
    backend.calls[0].resolve('/cache/f.jpg');

    q.notifyMainImageChange();
    await vi.advanceTimersByTimeAsync(300);
    q.notifyMainImageChange();
    await vi.advanceTimersByTimeAsync(150);   // past the first hold's end
    expect(started()).not.toContain('/held.png@512');
    await vi.advanceTimersByTimeAsync(300);
    expect(started()).toContain('/held.png@512');
  });

  it('keeps a request a prefetch also asked for, as a prefetch', async () => {
    const q = await load();
    fillBackground(q);
    const view = q.acquireThumbnail('/x.png', 512, 'visible');
    const guess = q.scheduleThumbnailGeneration('/x.png', 'prefetch');
    view.release();

    backend.calls[0].resolve('/cache/f.jpg');
    await flush();
    expect(started()).toContain('/x.png@512');
    backend.calls.find(c => c.path === '/x.png')!.resolve('/cache/x.jpg');
    await expect(guess).resolves.toBe('/cache/x.jpg');
  });
});

describe('Thumbnail', () => {
  it('still gets its thumbnail when another view of the same image unmounts', async () => {
    const q = await load();
    fillBackground(q);
    const first = render(<q.Thumbnail path="/x.png" delay={0} />);
    const second = render(<q.Thumbnail path="/x.png" delay={0} />);
    first.unmount();

    await act(async () => {
      backend.calls[0].resolve('/cache/f.jpg');
      await flush();
    });
    await act(async () => {
      backend.calls.find(c => c.path === '/x.png')!.resolve('/cache/x.jpg');
      await flush();
    });
    const img = second.container.querySelector('img');
    // Not the original: a cancelled request used to put the full file into the tile.
    expect(img?.getAttribute('src')).toBe('asset:///cache/x.jpg');
  });

  it('a warm-up tile never falls back to the full image', async () => {
    const q = await load();
    const view = render(<q.Thumbnail path="/x.png" delay={0} priority="prefetch" />);
    await act(async () => {
      backend.calls[0].reject('decode failed');
      await flush();
    });
    expect(view.container.querySelector('img')).toBeNull();
  });

  it('a tile on screen still falls back to the full image when its thumbnail fails', async () => {
    const q = await load();
    const view = render(<q.Thumbnail path="/x.png" delay={0} />);
    await act(async () => {
      backend.calls[0].reject('decode failed');
      await flush();
    });
    expect(view.container.querySelector('img')?.getAttribute('src')).toBe('asset:///x.png');
  });
});
