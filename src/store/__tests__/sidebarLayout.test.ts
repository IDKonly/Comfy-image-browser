import { describe, it, expect, beforeEach } from 'vitest';
import { useAppStore } from '../useAppStore';

describe('Sidebar width and columns per view', () => {
  beforeEach(() => {
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('starts as the Single and Batch sidebars looked before they were adjustable', () => {
    const s = useAppStore.getState();
    expect([s.singleSidebarWidth, s.singleColumns]).toEqual([288, 2]);
    expect([s.batchSidebarWidth, s.batchColumns]).toEqual([288, 2]);
  });

  it('keeps column counts within 1-12', () => {
    const { setSingleColumns, setBatchColumns } = useAppStore.getState();
    setSingleColumns(0);
    setBatchColumns(40);
    expect(useAppStore.getState().singleColumns).toBe(1);
    expect(useAppStore.getState().batchColumns).toBe(12);
    setSingleColumns(3);
    expect(useAppStore.getState().singleColumns).toBe(3);
  });

  it('saves each view separately', () => {
    const s = useAppStore.getState();
    s.setSingleSidebarWidth(410.6);
    s.setSingleColumns(4);
    s.setBatchSidebarWidth(350);
    s.setBatchColumns(3);
    s.setSidebarWidth(900);
    const saved = JSON.parse(localStorage.getItem('comfy-image-browser-storage')!).state;
    expect([saved.singleSidebarWidth, saved.singleColumns]).toEqual([411, 4]);
    expect([saved.batchSidebarWidth, saved.batchColumns]).toEqual([350, 3]);
    expect([saved.sidebarWidth, saved.peakingColumns]).toEqual([900, 4]);
  });
});
