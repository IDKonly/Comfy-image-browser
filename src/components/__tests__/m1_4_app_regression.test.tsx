import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ImageInfo } from '../../store/types';

const apiMocks = vi.hoisted(() => ({
  scanDirectory: vi.fn(),
  getMetadata: vi.fn(),
  getBatchKeys: vi.fn(),
  getTagSuggestions: vi.fn(),
  searchAdvancedImages: vi.fn(),
  moveFilesToFolder: vi.fn(),
  deleteToTrash: vi.fn(),
  moveToKeep: vi.fn(),
  undoMove: vi.fn(),
  updateScanFocus: vi.fn(),
  updateMobileServer: vi.fn(),
  setGraphMetadataFallback: vi.fn(),
  refreshNasMapping: vi.fn(),
  confirm: vi.fn(),
}));

vi.mock('../../api', () => ({
  api: {
    scanDirectory: (...args: any[]) => apiMocks.scanDirectory(...args),
    getMetadata: (...args: any[]) => apiMocks.getMetadata(...args),
    getBatchKeys: (...args: any[]) => apiMocks.getBatchKeys(...args),
    getTagSuggestions: (...args: any[]) => apiMocks.getTagSuggestions(...args),
    searchAdvancedImages: (...args: any[]) => apiMocks.searchAdvancedImages(...args),
    moveFilesToFolder: (...args: any[]) => apiMocks.moveFilesToFolder(...args),
    deleteToTrash: (...args: any[]) => apiMocks.deleteToTrash(...args),
    moveToKeep: (...args: any[]) => apiMocks.moveToKeep(...args),
    undoMove: (...args: any[]) => apiMocks.undoMove(...args),
    updateScanFocus: (...args: any[]) => apiMocks.updateScanFocus(...args),
    updateMobileServer: (...args: any[]) => apiMocks.updateMobileServer(...args),
    setGraphMetadataFallback: (...args: any[]) => apiMocks.setGraphMetadataFallback(...args),
    getFilterOptions: vi.fn().mockResolvedValue({ models: [], samplers: [] }),
    writeFilterFile: vi.fn().mockResolvedValue(undefined),
  },
  assetSrc: (path: string) => `asset://${path}`,
  refreshNasMapping: (...args: any[]) => apiMocks.refreshNasMapping(...args),
  listingChecksum: () => 'ok',
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(),
  confirm: (...args: any[]) => apiMocks.confirm(...args),
  message: vi.fn(),
}));

vi.mock('../../api/settings', () => ({
  settingsStore: {
    get: vi.fn(async () => null),
    set: vi.fn(async () => undefined),
    save: vi.fn(async () => undefined),
  },
}));

vi.mock('../../store/workshopFilterSync', () => ({
  startWorkshopFilterSync: vi.fn(async () => () => {}),
}));

vi.mock('../ZoomPanViewer', () => ({
  ZoomPanViewer: () => <div data-testid="mock-viewer" />,
}));
vi.mock('../ImageGrid', () => ({
  ImageGrid: () => <div data-testid="mock-grid" />,
}));
vi.mock('../layout/Inspector', () => ({
  Inspector: () => <div data-testid="mock-inspector" />,
}));
vi.mock('../layout/AppFooter', () => ({
  AppFooter: () => <div data-testid="mock-footer" />,
}));
vi.mock('../SettingsModal', () => ({ SettingsModal: () => null }));
vi.mock('../ImageContextMenu', () => ({ ImageContextMenu: () => null }));
vi.mock('../NasMoveDialog', () => ({ NasMoveDialog: () => null }));
vi.mock('../OpenFolderDialog', () => ({ OpenFolderDialog: () => null, openFolderDialog: vi.fn() }));
vi.mock('../WildcardTools', () => ({ WildcardTools: () => null }));
vi.mock('../TagClassifier', () => ({ TagClassifier: () => null }));
vi.mock('../toolkit/ToolkitPanel', () => ({ ToolkitPanel: () => null }));
vi.mock('../TagRefiner', () => ({ TagRefiner: () => null }));
vi.mock('../DebugPanel', () => ({ DebugPanel: () => null }));
vi.mock('../BatchCropModule', () => ({ BatchCropModule: () => null }));
vi.mock('../compare/CompareView', () => ({ CompareView: () => null }));

import App from '../../App';
import { ToastProvider } from '../Toast';
import { sanitizeSearchFolderName } from '../layout/Sidebar';
import { useAppStore } from '../../store/useAppStore';

const makeImg = (path: string): ImageInfo => ({
  path,
  name: path.split(/[\\/]/).pop() || path,
  mtime: 1,
  size: 1024,
});

const deferred = <T,>() => {
  let resolve!: (val: T) => void;
  let reject!: (err: any) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

const renderApp = async () => {
  const view = render(
    <ToastProvider>
      <App />
    </ToastProvider>
  );
  await act(async () => {
    await Promise.resolve();
  });
  return view;
};

describe('M1.4 App.tsx regressions (Challenger & Reviewer R2)', () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    useAppStore.setState(useAppStore.getInitialState(), true);

    apiMocks.scanDirectory.mockImplementation(async (folder: string) => ({
      folder,
      images: useAppStore.getState().images,
      initial_index: useAppStore.getState().currentIndex,
    }));
    apiMocks.getMetadata.mockResolvedValue({
      prompt: null, enhanced_prompt: null, negative_prompt: null,
      steps: null, sampler: null, cfg: null, seed: null, model: null, raw: '',
    });
    apiMocks.getBatchKeys.mockResolvedValue({});
    apiMocks.getTagSuggestions.mockResolvedValue([]);
    apiMocks.updateScanFocus.mockResolvedValue(undefined);
    apiMocks.updateMobileServer.mockResolvedValue(undefined);
    apiMocks.setGraphMetadataFallback.mockResolvedValue(undefined);
    apiMocks.refreshNasMapping.mockResolvedValue(undefined);
  });

  it('handleUndo restores images into drive-root ("C:/", "D:\\") and POSIX root ("/") folder listings', async () => {
    // Case 1: Windows drive-root "C:/"
    useAppStore.setState({
      folderPath: 'C:/',
      images: [makeImg('C:/b.png')],
      currentIndex: 0,
      undoStack: [
        {
          type: 'trash',
          targetFolder: '_Trash',
          originalImages: [{ index: 0, info: makeImg('C:/a.png') }],
        },
      ],
    });
    apiMocks.undoMove.mockResolvedValueOnce('C:/a.png');

    const view = await renderApp();
    await act(async () => {
      fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
      await Promise.resolve();
    });

    expect(apiMocks.undoMove).toHaveBeenCalledWith('C:/a.png', 'C:/_Trash/a.png');
    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['C:/a.png', 'C:/b.png']);
    view.unmount();

    // Case 2: Windows backslash drive-root "D:\\" with recursive subfolder
    useAppStore.setState({
      folderPath: 'D:\\',
      recursive: true,
      images: [],
      currentIndex: 0,
      undoStack: [
        {
          type: 'keep',
          targetFolder: '_Keep',
          originalImages: [{ index: 0, info: makeImg('D:\\sub\\x.png') }],
        },
      ],
    });
    apiMocks.undoMove.mockResolvedValueOnce('D:\\sub\\x.png');

    const view2 = await renderApp();
    await act(async () => {
      fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
      await Promise.resolve();
    });

    expect(apiMocks.undoMove).toHaveBeenCalledWith('D:\\sub\\x.png', 'D:\\sub/_Keep/x.png');
    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['D:\\sub\\x.png']);
    view2.unmount();

    // Case 3: POSIX root "/"
    useAppStore.setState({
      folderPath: '/',
      recursive: false,
      images: [makeImg('/b.png')],
      currentIndex: 0,
      undoStack: [
        {
          type: 'trash',
          targetFolder: '_Trash',
          originalImages: [{ index: 0, info: makeImg('/a.png') }],
        },
      ],
    });
    apiMocks.undoMove.mockResolvedValueOnce('/a.png');

    await renderApp();
    await act(async () => {
      fireEvent.keyDown(window, { key: 'z', ctrlKey: true });
      await Promise.resolve();
    });

    expect(apiMocks.undoMove).toHaveBeenCalledWith('/a.png', '/_Trash/a.png');
    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['/a.png', '/b.png']);
  });

  it('guards rapid double handleDelete while IPC is pending and removes only the first image', async () => {
    const pending = deferred<void>();
    apiMocks.deleteToTrash.mockReturnValue(pending.promise);

    useAppStore.setState({
      folderPath: 'C:/out',
      images: [makeImg('C:/out/a.png'), makeImg('C:/out/b.png'), makeImg('C:/out/c.png')],
      currentIndex: 0,
    });

    await renderApp();
    const deleteKey = useAppStore.getState().shortcuts.delete;

    act(() => {
      fireEvent.keyDown(window, { key: deleteKey });
      fireEvent.keyDown(window, { key: deleteKey });
    });

    expect(apiMocks.deleteToTrash).toHaveBeenCalledTimes(1);
    expect(apiMocks.deleteToTrash).toHaveBeenCalledWith(['C:/out/a.png']);

    await act(async () => {
      pending.resolve();
      await Promise.resolve();
    });

    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['C:/out/b.png', 'C:/out/c.png']);
    expect(useAppStore.getState().undoStack).toHaveLength(1);
  });

  it('guards rapid double handleKeep while IPC is pending and removes only the first image', async () => {
    const pending = deferred<void>();
    apiMocks.moveToKeep.mockReturnValue(pending.promise);

    useAppStore.setState({
      folderPath: 'C:/out',
      images: [makeImg('C:/out/a.png'), makeImg('C:/out/b.png'), makeImg('C:/out/c.png')],
      currentIndex: 0,
    });

    await renderApp();
    const keepKey = useAppStore.getState().shortcuts.keep;

    act(() => {
      fireEvent.keyDown(window, { key: keepKey });
      fireEvent.keyDown(window, { key: keepKey });
    });

    expect(apiMocks.moveToKeep).toHaveBeenCalledTimes(1);
    expect(apiMocks.moveToKeep).toHaveBeenCalledWith(['C:/out/a.png']);

    await act(async () => {
      pending.resolve();
      await Promise.resolve();
    });

    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['C:/out/b.png', 'C:/out/c.png']);
    expect(useAppStore.getState().undoStack).toHaveLength(1);
  });

  it('guards concurrent delete during _Trash confirm dialog and clears lock if user cancels', async () => {
    const pendingConfirm = deferred<boolean>();
    apiMocks.confirm.mockReturnValueOnce(pendingConfirm.promise);
    apiMocks.deleteToTrash.mockResolvedValue(undefined);

    useAppStore.setState({
      folderPath: 'C:/out/_Trash',
      images: [makeImg('C:/out/_Trash/a.png'), makeImg('C:/out/_Trash/b.png')],
      currentIndex: 0,
    });

    await renderApp();
    const deleteKey = useAppStore.getState().shortcuts.delete;

    act(() => {
      fireEvent.keyDown(window, { key: deleteKey });
      fireEvent.keyDown(window, { key: deleteKey });
    });

    expect(apiMocks.confirm).toHaveBeenCalledTimes(1);

    // User cancels permanent delete
    await act(async () => {
      pendingConfirm.resolve(false);
      await Promise.resolve();
    });
    expect(apiMocks.deleteToTrash).not.toHaveBeenCalled();
    expect(useAppStore.getState().images).toHaveLength(2);

    // Lock was cleared in finally, so subsequent delete succeeds
    apiMocks.confirm.mockResolvedValueOnce(true);
    await act(async () => {
      fireEvent.keyDown(window, { key: deleteKey });
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(apiMocks.deleteToTrash).toHaveBeenCalledTimes(1);
    expect(apiMocks.deleteToTrash).toHaveBeenCalledWith(['C:/out/_Trash/a.png']);
    expect(useAppStore.getState().images.map(i => i.path)).toEqual(['C:/out/_Trash/b.png']);
  });

  it('App.tsx moveSearchResults uses the exact same sanitizeSearchFolderName output as Sidebar preview', async () => {
    const cases: Array<[string, string]> = [
      ['Blue Eyes', 'blue_eyes'],
      ['foo:bar', 'foobar'],
      ['소녀 1girl', '소녀_1girl'],
      [':::', 'filtered_results'],
    ];

    for (const [query, expected] of cases) {
      expect(sanitizeSearchFolderName(query)).toBe(expected);

      vi.clearAllMocks();
      const resultImg = makeImg('C:/out/match.png');
      useAppStore.setState({
        folderPath: 'C:/out',
        images: [resultImg],
        currentIndex: 0,
      });
      apiMocks.scanDirectory.mockResolvedValue({
        folder: 'C:/out',
        images: [resultImg],
        initial_index: 0,
      });
      apiMocks.searchAdvancedImages.mockResolvedValue([resultImg]);
      apiMocks.moveFilesToFolder.mockResolvedValue(undefined);
      apiMocks.confirm.mockResolvedValue(true);

      const view = await renderApp();
      const input = document.getElementById('search-input') as HTMLInputElement;
      expect(input).toBeTruthy();

      fireEvent.change(input, { target: { value: query } });
      await act(async () => {
        fireEvent.keyDown(input, { key: 'Enter' });
        await Promise.resolve();
      });

      await waitFor(() => {
        expect(screen.getByText(`to /${expected}`)).toBeInTheDocument();
      });

      const saveBtn = screen.getByText(`to /${expected}`).closest('button')!;
      await act(async () => {
        fireEvent.click(saveBtn);
        await Promise.resolve();
        await Promise.resolve();
      });

      expect(apiMocks.confirm).toHaveBeenCalledWith(`Move 1 files to "${expected}"?`);
      expect(apiMocks.moveFilesToFolder).toHaveBeenCalledWith(['C:/out/match.png'], expected);
      view.unmount();
    }
  });
});
