import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const apiMocks = vi.hoisted(() => ({
  getThumbnail: vi.fn(),
  getImageDimensions: vi.fn(),
}));

vi.mock('../../api', () => ({
  api: {
    getThumbnail: (...args: any[]) => apiMocks.getThumbnail(...args),
    getImageDimensions: (...args: any[]) => apiMocks.getImageDimensions(...args),
    copyImageToClipboard: vi.fn(),
  },
  assetSrc: (path: string, t?: number) => `asset://${path}${t ? `?t=${t}` : ''}`,
}));

vi.mock('@tauri-apps/plugin-opener', () => ({
  revealItemInDir: vi.fn(),
}));

import { useAppStore } from '../../store/useAppStore';
import { ToastProvider, useToast } from '../Toast';
import { ImageContextMenu } from '../ImageContextMenu';
import { ZoomPanViewer } from '../ZoomPanViewer';
import { ImageGrid } from '../ImageGrid';

const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

describe('M1.4 Viewer / Grid / Thumbnail / ContextMenu / Toast hotfixes', () => {
  beforeEach(() => {
    localStorage.clear();
    apiMocks.getThumbnail.mockReset();
    apiMocks.getImageDimensions.mockReset();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('Toast caps active toasts at 5 and clears timers on removeToast and unmount', () => {
    vi.useFakeTimers();
    const clearSpy = vi.spyOn(globalThis, 'clearTimeout');
    let push!: (m: string, t?: 'success' | 'error' | 'info') => void;
    const Trigger = () => {
      push = useToast().showToast;
      return null;
    };

    const view = render(
      <ToastProvider>
        <Trigger />
      </ToastProvider>
    );

    act(() => {
      for (let i = 1; i <= 7; i++) push(`msg-${i}`, 'info');
    });

    expect(screen.queryByText('msg-1')).toBeNull();
    expect(screen.queryByText('msg-2')).toBeNull();
    for (let i = 3; i <= 7; i++) expect(screen.getByText(`msg-${i}`)).toBeInTheDocument();

    // Dismissing one clears its timer
    const dismissButtons = screen.getAllByLabelText('Dismiss');
    act(() => {
      fireEvent.click(dismissButtons[0]);
    });
    expect(clearSpy).toHaveBeenCalled();

    const callsBeforeUnmount = clearSpy.mock.calls.length;
    view.unmount();
    expect(clearSpy.mock.calls.length).toBeGreaterThan(callsBeforeUnmount);
  });

  it('ImageContextMenu disables compareFollow before pinning and matches landed slot normalized', () => {
    const showToast = vi.fn();
    useAppStore.setState({
      compareFollow: true,
      compareSlots: [null, null],
      compareActiveSlot: 0,
    });

    render(
      <ImageContextMenu
        menu={{ x: 10, y: 10, path: 'C:\\Out\\Test.png' }}
        onClose={vi.fn()}
        showToast={showToast}
      />
    );

    fireEvent.click(screen.getByText('Add to Compare'));
    const s = useAppStore.getState();
    expect(s.compareFollow).toBe(false);
    expect(s.compareSlots[0]).toBe('C:\\Out\\Test.png');
    expect(showToast).toHaveBeenCalledWith('Pinned as A', 'success');
    expect(s.viewMode).toBe('Batch');
    expect(s.batchSubMode).toBe('compare');
  });

  it('Thumbnail stops spinner on prefetch error and evicts broken cached URL on <img> onError using reloadTimestamp', async () => {
    vi.resetModules();
    const { Thumbnail, cachedThumbUrl, GRID_THUMB_SIZE } = await import('../Thumbnail');

    // 1) Prefetch failure sets loading=false (spinner removed, no fallback img)
    apiMocks.getThumbnail.mockRejectedValueOnce(new Error('fail'));
    const prefetchView = render(<Thumbnail path="/prefetch.png" mtime={1} reloadTimestamp={7} delay={0} priority="prefetch" />);
    await act(async () => { await flush(); });
    expect(prefetchView.container.querySelector('.animate-spin')).toBeNull();
    expect(prefetchView.container.querySelector('img')).toBeNull();

    // 2) Visible thumbnail succeeds, caches URL, then <img> onError evicts cache and uses reloadTimestamp fallback
    apiMocks.getThumbnail.mockResolvedValueOnce('/cache/bad.jpg');
    const visView = render(<Thumbnail path="/vis.png" mtime={2} reloadTimestamp={99} delay={0} priority="visible" />);
    await act(async () => { await flush(); });
    expect(cachedThumbUrl('/vis.png', GRID_THUMB_SIZE, 2, 99)).toBe('asset:///cache/bad.jpg?t=99');

    const img = visView.container.querySelector('img')!;
    expect(img.getAttribute('src')).toBe('asset:///cache/bad.jpg?t=99');
    fireEvent.error(img);
    expect(cachedThumbUrl('/vis.png', GRID_THUMB_SIZE, 2, 99)).toBeNull();
    expect(visView.container.querySelector('img')?.getAttribute('src')).toBe('asset:///vis.png?t=99');
  });

  it('ZoomPanViewer supports window drag pan, multiplicative wheel zoom, toolbar centered zoom, index-shift zoom preservation, and full-res onError', async () => {
    apiMocks.getThumbnail.mockReturnValue(new Promise(() => {}));
    const images = [
      { path: '/a.png', mtime: 1 },
      { path: '/b.png', mtime: 2 },
    ];
    const { container, rerender } = render(
      <ZoomPanViewer images={images} currentIndex={0} reloadTimestamp={0} />
    );

    const stage = container.querySelector('.cursor-grab')!;
    const currentImg = () => container.querySelector('img[src="asset:///a.png"]') as HTMLImageElement;

    // Toolbar zoom in & center position scaling
    fireEvent.mouseDown(stage, { button: 0, clientX: 100, clientY: 100 });
    fireEvent.mouseMove(window, { clientX: 120, clientY: 130 });
    expect(currentImg().style.transform).toContain('translate(20px, 30px) scale(1)');

    // Release on blur ends drag
    fireEvent.blur(window);
    fireEvent.mouseMove(window, { clientX: 500, clientY: 500 });
    expect(currentImg().style.transform).toContain('translate(20px, 30px) scale(1)');

    // Toolbar zoom-in scales position around center (1 -> 1.25 multiplies offset by 1.25)
    fireEvent.click(screen.getByLabelText('Zoom in'));
    expect(currentImg().style.transform).toBe('translate(25px, 37.5px) scale(1.25)');

    // Multiplicative wheel zoom
    fireEvent.wheel(container.firstElementChild!, { deltaY: -100 });
    expect(currentImg().style.transform).toContain(`scale(${1.25 * 1.15})`);

    // Index shift keeping same shownPath preserves zoom/pan
    rerender(
      <ZoomPanViewer
        images={[{ path: '/prepended.png', mtime: 0 }, ...images]}
        currentIndex={1}
        reloadTimestamp={0}
      />
    );
    expect(currentImg().style.transform).toContain(`scale(${1.25 * 1.15})`);

    // Full-res onError reveals img (opacity-100 instead of staying opacity-0)
    fireEvent.error(currentImg());
    expect(currentImg().className).toContain('opacity-100');
  });

  it('ImageGrid does not cache [0, 0] dims and resets scrollTop to 0 when images change without anchor match', async () => {
    class MockRO {
      cb: ResizeObserverCallback;
      constructor(cb: ResizeObserverCallback) { this.cb = cb; }
      observe() {}
      disconnect() {}
    }
    vi.stubGlobal('ResizeObserver', MockRO);
    vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(300);
    vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(400);

    apiMocks.getThumbnail.mockReturnValue(new Promise(() => {}));
    apiMocks.getImageDimensions.mockResolvedValueOnce([[0, 0], [100, 100]]);

    useAppStore.setState({ viewMode: 'Peaking', peakingColumns: 1 });
    const listA = Array.from({ length: 2 }, (_, i) => ({
      path: `/a/${i}.png`,
      name: `${i}.png`,
      mtime: 1,
      size: 10,
    }));

    const { container, rerender } = render(
      <ImageGrid images={listA} currentIndex={0} batchRange={null} setCurrentIndex={vi.fn()} reloadTimestamp={0} />
    );
    await act(async () => { await flush(); });

    // [0, 0] was NOT cached, so switching back to listA will request /a/0.png again
    const scroller = container.firstElementChild as HTMLDivElement;
    scroller.scrollTop = 250;
    fireEvent.scroll(scroller);

    apiMocks.getImageDimensions.mockResolvedValue([[100, 100]]);
    const listB = [{ path: '/b/0.png', name: '0.png', mtime: 1, size: 10 }];
    rerender(
      <ImageGrid images={listB} currentIndex={0} batchRange={null} setCurrentIndex={vi.fn()} reloadTimestamp={0} />
    );
    await act(async () => { await flush(); });
    expect(scroller.scrollTop).toBe(0);

    // Rerender listA: /a/0.png (had [0, 0]) is requested again while /a/1.png (had [100, 100]) was cached
    apiMocks.getImageDimensions.mockClear();
    rerender(
      <ImageGrid images={[...listA]} currentIndex={0} batchRange={null} setCurrentIndex={vi.fn()} reloadTimestamp={0} />
    );
    await act(async () => { await flush(); });
    expect(apiMocks.getImageDimensions).toHaveBeenCalledWith(['/a/0.png']);
  });
});
