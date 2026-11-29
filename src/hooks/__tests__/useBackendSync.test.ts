import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mocks = vi.hoisted(() => ({
  updateMobileServer: vi.fn(),
  setGraphMetadataFallback: vi.fn(),
  initUnifiedSettings: vi.fn(),
}));

vi.mock('../../api', () => ({
  api: {
    updateMobileServer: (...args: any[]) => mocks.updateMobileServer(...args),
    setGraphMetadataFallback: (...args: any[]) => mocks.setGraphMetadataFallback(...args),
  },
}));

vi.mock('../../api/settings', () => ({
  initUnifiedSettings: (...args: any[]) => mocks.initUnifiedSettings(...args),
}));

import { useAppStore } from '../../store/useAppStore';
import { useBackendSync } from '../useBackendSync';

describe('useBackendSync hydration gate & bind error handling', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useAppStore.setState(useAppStore.getInitialState(), true);
  });

  it('gates updateMobileServer and setGraphMetadataFallback until initUnifiedSettings completes, and stores lastError', async () => {
    let resolveInit!: () => void;
    mocks.initUnifiedSettings.mockImplementationOnce(
      () => new Promise<void>((res) => { resolveInit = res; }),
    );
    mocks.updateMobileServer.mockResolvedValueOnce({
      running: false,
      boundPort: null,
      localOnly: true,
      url: null,
      lastError: 'Address already in use (os error 10048)',
    });
    mocks.setGraphMetadataFallback.mockResolvedValueOnce(undefined);

    const showToast = vi.fn();
    renderHook(() => useBackendSync(showToast));

    // Before hydration resolves, backend sync calls must not fire
    expect(mocks.updateMobileServer).not.toHaveBeenCalled();
    expect(mocks.setGraphMetadataFallback).not.toHaveBeenCalled();

    await act(async () => {
      resolveInit();
      await Promise.resolve();
      await Promise.resolve();
    });

    await waitFor(() => {
      expect(mocks.updateMobileServer).toHaveBeenCalledTimes(1);
      expect(mocks.setGraphMetadataFallback).toHaveBeenCalledTimes(1);
    });

    expect(useAppStore.getState().mobileServerError).toBe('Address already in use (os error 10048)');
    expect(showToast).toHaveBeenCalledWith(
      'Server Sync Error: Address already in use (os error 10048)',
      'error',
    );
  });
});
