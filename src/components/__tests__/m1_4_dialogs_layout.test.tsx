import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { confirm } from '@tauri-apps/plugin-dialog';
import { ModalLayout } from '../ui/ModalLayout';
import { FilterPanel } from '../FilterPanel';
import { Sidebar, sanitizeSearchFolderName } from '../layout/Sidebar';
import { SettingsModal } from '../SettingsModal';
import { NasSettings } from '../NasSettings';
import { OpenFolderDialog, openFolderDialog } from '../OpenFolderDialog';
import { NasMoveDialog, openNasMove } from '../NasMoveDialog';
import { DebugPanel } from '../DebugPanel';
import { AppHeader } from '../layout/AppHeader';
import { useAppStore, DEFAULT_SHORTCUTS } from '../../store/useAppStore';
import { api, nasLocalRoot } from '../../api';

vi.mock('../../api', () => ({
  nasLocalRoot: vi.fn().mockResolvedValue(null),
  refreshNasMapping: vi.fn().mockResolvedValue(undefined),
  api: {
    getFilterOptions: vi.fn().mockResolvedValue({ models: ['m1'], samplers: ['euler'] }),
    getTagSuggestions: vi.fn().mockResolvedValue([['blue_eyes', 12], ['blonde_hair', 8]]),
    getThumbnail: vi.fn().mockResolvedValue(''),
    getImageDimensions: vi.fn().mockResolvedValue({}),
    getBatchKeys: vi.fn().mockResolvedValue({}),
    getLocalIp: vi.fn().mockRejectedValue(new Error('no ip')),
    mobilePasswordSet: vi.fn().mockResolvedValue(false),
    updateMobileServer: vi.fn().mockRejectedValue(new Error('port busy')),
    clearDatabase: vi.fn().mockResolvedValue(undefined),
    scanDirectory: vi.fn().mockResolvedValue({ images: [] }),
    indexFolder: vi.fn().mockResolvedValue(undefined),
    nasLoadConfig: vi.fn().mockResolvedValue({ url: '', token: '', localRoot: '', remoteRoot: '' }),
    nasSaveConfig: vi.fn().mockResolvedValue(undefined),
    nasRoots: vi.fn().mockResolvedValue(['D:\\']),
    nasSubfolders: vi.fn().mockResolvedValue([{ path: 'D:\\sub', name: 'sub' }]),
    nasMove: vi.fn().mockResolvedValue({ moved: [], failed: [] }),
    folderTree: vi.fn().mockResolvedValue([{ path: 'C:\\', name: 'C:\\', images: -1, hasChildren: true }]),
    getDbStatus: vi.fn().mockResolvedValue({ total_images: 5, folder_images: 2, samples: [], db_path: undefined }),
    getLogs: vi.fn().mockResolvedValue('backend log line 1'),
    getSettings: vi.fn().mockResolvedValue(null),
    patchSettings: vi.fn().mockResolvedValue({}),
  },
}));

vi.mock('../ImageGrid', () => ({
  ImageGrid: () => <div data-testid="mock-grid" />,
}));

describe('M1.4 Dialogs, Settings, and Layout regressions', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useAppStore.setState({
      folderPath: null,
      images: [],
      recentFolders: [],
      favoriteFolders: [],
      batchMap: { 0: [0, 1] },
      currentMetadata: {
        prompt: 'old', enhanced_prompt: null, negative_prompt: null,
        steps: null, sampler: null, cfg: null, seed: null, model: null, raw: '',
      },
    });
  });

  it('ModalLayout exposes dialog ARIA attrs and blurs active text entry on first Esc before closing', () => {
    const onClose = vi.fn();
    render(
      <ModalLayout onClose={onClose} title="Test Dialog">
        <input aria-label="Inside input" />
      </ModalLayout>
    );

    const dialog = screen.getByRole('dialog');
    expect(dialog).toHaveAttribute('aria-modal', 'true');
    const heading = screen.getByText('Test Dialog');
    expect(dialog).toHaveAttribute('aria-labelledby', heading.id);

    const input = screen.getByLabelText('Inside input');
    input.focus();
    expect(document.activeElement).toBe(input);

    // First Escape blurs text input instead of closing
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).not.toHaveBeenCalled();
    expect(document.activeElement).not.toBe(input);

    // Second Escape closes modal
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('FilterPanel blurs select on change and closes on Escape', async () => {
    const onClose = vi.fn();
    const onFilterChange = vi.fn();
    render(
      <FilterPanel
        folderPath="C:/out"
        active={{ model: '', sampler: '' }}
        onFilterChange={onFilterChange}
        onClose={onClose}
      />
    );
    await waitFor(() => expect(screen.getByRole('option', { name: 'm1' })).toBeInTheDocument());

    const [modelSelect] = screen.getAllByRole('combobox') as HTMLSelectElement[];
    modelSelect.focus();
    fireEvent.change(modelSelect, { target: { value: 'm1' } });
    expect(document.activeElement).not.toBe(modelSelect);

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('Sidebar sanitizes Unicode folder names, honors executedSearchQuery, and guards IME/Arrow keys', async () => {
    expect(sanitizeSearchFolderName('한글 테스트: <tag>')).toBe('한글_테스트_tag');
    expect(sanitizeSearchFolderName('..')).toBe('filtered_results');
    expect(sanitizeSearchFolderName('   ...   ')).toBe('filtered_results');

    const handleSearch = vi.fn().mockResolvedValue(undefined);
    const setSearchQuery = vi.fn();
    const onClearSearch = vi.fn();
    const parentKeyDown = vi.fn();

    const { rerender } = render(
      <div onKeyDown={parentKeyDown}>
        <Sidebar
          searchQuery="live_typed"
          executedSearchQuery="한글"
          setSearchQuery={setSearchQuery}
          handleSearch={handleSearch}
          onClearSearch={onClearSearch}
          handleAutoClassify={vi.fn()}
          showFilters={false}
          setShowFilters={vi.fn()}
          folderPath="C:/out"
          isSearching={true}
          moveSearchResults={vi.fn()}
          images={[]}
          currentIndex={0}
          batchRange={null}
          setCurrentIndex={vi.fn()}
          reloadTimestamp={0}
          activeFilters={{ model: '', sampler: '' }}
          handleFilterChange={vi.fn()}
        />
      </div>
    );

    // Hidden when images.length === 0
    expect(screen.queryByText(/Save 0 Results/i)).not.toBeInTheDocument();

    // Visible with images and executedSearchQuery preview
    rerender(
      <div onKeyDown={parentKeyDown}>
        <Sidebar
          searchQuery="live_typed"
          executedSearchQuery="한글"
          setSearchQuery={setSearchQuery}
          handleSearch={handleSearch}
          onClearSearch={onClearSearch}
          handleAutoClassify={vi.fn()}
          showFilters={false}
          setShowFilters={vi.fn()}
          folderPath="C:/out"
          isSearching={true}
          moveSearchResults={vi.fn()}
          images={[{ path: 'C:/out/1.png', name: '1.png', mtime: 1, size: 1 }]}
          currentIndex={0}
          batchRange={null}
          setCurrentIndex={vi.fn()}
          reloadTimestamp={0}
          activeFilters={{ model: '', sampler: '' }}
          handleFilterChange={vi.fn()}
        />
      </div>
    );
    expect(screen.getByText('to /한글')).toBeInTheDocument();

    const input = screen.getByPlaceholderText('Filter prompt...');
    // IME Process key must not fire handleSearch
    fireEvent.keyDown(input, { key: 'Process' });
    expect(handleSearch).not.toHaveBeenCalled();

    // Escape stops propagation so parent viewer does not see it
    parentKeyDown.mockClear();
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(onClearSearch).toHaveBeenCalledTimes(1);
    expect(parentKeyDown).not.toHaveBeenCalled();
  });

  it('NasSettings validates http/https URL and notifies onDirtyChange', async () => {
    const showToast = vi.fn();
    const onDirtyChange = vi.fn();
    render(<NasSettings showToast={showToast} onDirtyChange={onDirtyChange} />);

    const urlInput = screen.getByPlaceholderText('http://192.168.50.48:4882');
    fireEvent.change(urlInput, { target: { value: 'ftp://bad-host' } });

    expect(onDirtyChange).toHaveBeenLastCalledWith(true);
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(showToast).toHaveBeenCalledWith(expect.stringMatching(/http:\/\/ or https:\/\//i), 'error');
    });
    expect(api.nasSaveConfig).not.toHaveBeenCalled();
  });

  it('SettingsModal prevents close on invalid port, ignores IME/Enter in shortcuts, and shows IP fallback & sync errors', async () => {
    useAppStore.setState({
      mobileServerSettings: {
        enabled: true, port: 4882, localOnly: false, authorizedFolders: [], nsfwTags: [],
      },
    });
    const onClose = vi.fn();
    const setShortcuts = vi.fn();
    const showToast = vi.fn();

    render(
      <SettingsModal
        show={true}
        onClose={onClose}
        shortcuts={DEFAULT_SHORTCUTS}
        setShortcuts={setShortcuts}
        folderPath={null}
        sortMethod="Newest"
        recursive={false}
        setImages={vi.fn()}
        showToast={showToast}
      />
    );

    await waitFor(() => {
      expect(screen.getByText('http://unavailable:4882')).toBeInTheDocument();
    });

    // Force Sync failure renders error text and hides Access URL
    fireEvent.click(screen.getByText('Force Sync'));
    await waitFor(() => {
      expect(screen.getByText(/Sync failed:/)).toBeInTheDocument();
    });
    expect(screen.queryByText('http://unavailable:4882')).toBeNull();

    // Invalid port blocks closing
    const portInput = screen.getByTitle('Applied when you leave the box or press Enter');
    fireEvent.change(portInput, { target: { value: '99999' } });
    fireEvent.click(screen.getByLabelText('Close'));
    expect(onClose).not.toHaveBeenCalled();

    // Shortcuts ignore 'Process', 'Enter', 'Backspace', and lowercase single letters
    const keepShortcut = screen.getByLabelText('Shortcut for keep');
    fireEvent.keyDown(keepShortcut, { key: 'Process' });
    fireEvent.keyDown(keepShortcut, { key: 'Enter' });
    fireEvent.keyDown(keepShortcut, { key: 'Backspace' });
    expect(setShortcuts).not.toHaveBeenCalled();

    fireEvent.keyDown(keepShortcut, { key: 'K' });
    expect(setShortcuts).toHaveBeenCalledWith(expect.objectContaining({ keep: 'k' }));

    // Clear DB resets batchMap and currentMetadata
    vi.mocked(confirm).mockResolvedValueOnce(true);
    fireEvent.click(screen.getByText(/Initialize & Rebuild Database/i));
    await waitFor(() => {
      expect(useAppStore.getState().batchMap).toEqual({});
      expect(useAppStore.getState().currentMetadata).toBeNull();
    });
  });

  it('NasMoveDialog preserves D:/ on parentOf and validates pending newName on Move', async () => {
    const showToast = vi.fn();
    render(<NasMoveDialog showToast={showToast} />);

    await act(async () => {
      openNasMove(['C:/a.png']);
    });

    await waitFor(() => {
      expect(screen.getByText('sub')).toBeInTheDocument();
    });

    // Enter D:\sub, then click Up one folder -> should return to D:/
    fireEvent.click(screen.getByText('sub'));
    expect(screen.getByTitle('D:\\sub')).toBeInTheDocument();

    fireEvent.click(screen.getByLabelText('Up one folder'));
    expect(screen.getByTitle('D:/')).toBeInTheDocument();

    // Invalid newName ".." is rejected when clicking Move directly
    const newInput = screen.getByPlaceholderText('New folder here');
    fireEvent.change(newInput, { target: { value: '..' } });
    fireEvent.click(screen.getByRole('button', { name: /Move 1 here/i }));
    expect(api.nasMove).not.toHaveBeenCalled();
    expect(showToast).toHaveBeenCalledWith(expect.any(String), 'error');

    // Valid newName is appended directly when clicking Move
    fireEvent.change(newInput, { target: { value: 'sub_ok' } });
    fireEvent.click(screen.getByRole('button', { name: /Move 1 here/i }));
    await waitFor(() => {
      expect(api.nasMove).toHaveBeenCalledWith(['C:/a.png'], 'D:/sub_ok', true);
    });
  });

  it('OpenFolderDialog falls back to PC when NAS tree fails and sets tree ARIA attributes', async () => {
    vi.mocked(nasLocalRoot).mockResolvedValueOnce('Z:/nas');
    vi.mocked(api.folderTree).mockImplementation(async (path?: string) => {
      if (path === 'Z:/nas') throw new Error('NAS offline');
      return [{ path: 'C:\\', name: 'C:\\', images: -1, hasChildren: true }];
    });

    render(<OpenFolderDialog onOpen={vi.fn()} />);
    await act(async () => {
      openFolderDialog();
    });

    await waitFor(() => {
      expect(screen.getByText('This PC')).toBeInTheDocument();
      expect(screen.getByRole('treeitem')).toHaveAttribute('aria-level', '1');
    });
    expect(screen.getByText('This PC')).toBeInTheDocument();
  });

  it('NasMoveDialog keeps trailing-slash drive/POSIX root selected in subfolders and restores from settings.json', async () => {
    vi.mocked(api.nasRoots).mockResolvedValueOnce(['E:\\', 'D:\\']);
    vi.mocked(api.nasSubfolders).mockImplementation(async (dir: string) => {
      if (dir === 'D:\\') return [{ path: 'D:/sub', name: 'sub' }];
      return [];
    });

    const { unmount } = render(<NasMoveDialog showToast={vi.fn()} />);
    await act(async () => {
      openNasMove(['C:/a.png']);
    });

    const select = await screen.findByRole('combobox') as HTMLSelectElement;
    expect(select.value).toBe('E:\\');

    fireEvent.change(select, { target: { value: 'D:\\' } });
    fireEvent.click(await screen.findByText('sub'));

    expect(screen.getByTitle('D:/sub')).toBeInTheDocument();
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('D:\\');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    unmount();

    // Reopening with saved subfolder under trailing-slash root restores D:/sub and keeps root D:\
    vi.mocked(api.getSettings).mockResolvedValueOnce({
      nas: { url: '', localRoot: '', remoteRoot: '', lastFolder: 'D:/sub', deleteLocal: true },
    } as any);
    vi.mocked(api.nasRoots).mockResolvedValueOnce(['E:\\', 'D:\\']);
    const second = render(<NasMoveDialog showToast={vi.fn()} />);
    await act(async () => {
      openNasMove(['C:/a.png']);
    });
    await waitFor(() => {
      expect(screen.getByTitle('D:/sub')).toBeInTheDocument();
    });
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('D:\\');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    second.unmount();

    // POSIX root "/" edge case
    vi.mocked(api.nasRoots).mockResolvedValueOnce(['/other', '/']);
    vi.mocked(api.nasSubfolders).mockImplementation(async (dir: string) => {
      if (dir === '/') return [{ path: '/sub', name: 'sub' }];
      return [];
    });
    const third = render(<NasMoveDialog showToast={vi.fn()} />);
    await act(async () => {
      openNasMove(['C:/a.png']);
    });
    const posixSelect = await screen.findByRole('combobox') as HTMLSelectElement;
    fireEvent.change(posixSelect, { target: { value: '/' } });
    fireEvent.click(await screen.findByText('sub'));
    expect(screen.getByTitle('/sub')).toBeInTheDocument();
    expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('/');
    expect(screen.getByLabelText('Up one folder')).not.toBeDisabled();
    fireEvent.click(screen.getByLabelText('Up one folder'));
    expect(screen.getByTitle('/')).toBeInTheDocument();
    expect(screen.getByLabelText('Up one folder')).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    third.unmount();
  });

  it('OpenFolderDialog handles null api.folderTree() resolution without unhandled rejection', async () => {
    useAppStore.setState({ folderPath: 'C:/out/sub' });
    vi.mocked(nasLocalRoot).mockResolvedValueOnce(null);
    vi.mocked(api.folderTree).mockResolvedValueOnce(null as unknown as []);

    render(<OpenFolderDialog onOpen={vi.fn()} />);
    await act(async () => {
      openFolderDialog();
    });

    await waitFor(() => {
      expect(screen.getByText('Nothing here.')).toBeInTheDocument();
    });
    expect(screen.getByTitle('C:/out/sub')).toBeInTheDocument();
  });

  it('DebugPanel loads logs when folderPath is null, handles Esc, and renders db_path ?? N/A', async () => {
    const onClose = vi.fn();
    const { rerender } = render(<DebugPanel folderPath={null} onClose={onClose} />);

    await waitFor(() => {
      expect(screen.getByText('backend log line 1')).toBeInTheDocument();
    });
    expect(api.getDbStatus).not.toHaveBeenCalled();

    rerender(<DebugPanel folderPath="C:/out" onClose={onClose} />);
    await waitFor(() => {
      expect(screen.getByText('N/A')).toBeInTheDocument();
    });

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('AppHeader omits dir=rtl on recent paths and does not clip bottom row with overflow-hidden', () => {
    const { container } = render(
      <AppHeader
        viewMode="Single" setViewMode={vi.fn()}
        batchSubMode="grid" setBatchSubMode={vi.fn()}
        setShowWildcards={vi.fn()} setShowTagClassifier={vi.fn()} setShowToolkit={vi.fn()}
        recursive={false} setRecursive={vi.fn()}
        handleRandom={vi.fn()} handleClassifyNsfw={vi.fn()}
        images={[{ path: 'C:/1.png' }]}
        handleKeep={vi.fn()} handleDelete={vi.fn()}
        isTrashFolder={false} actionCount={1} checkedCount={0}
        setShowSettings={vi.fn()} handleOpenFolder={vi.fn()}
        shortcuts={DEFAULT_SHORTCUTS} setWorkshopTargetPaths={vi.fn()}
        recentFolders={['C:\\Users\\art\\output']}
        folderPath={null} handleOpenRecent={vi.fn()}
      />
    );

    fireEvent.click(screen.getByTitle('Recent folders'));
    const pathEl = screen.getByText('C:\\Users\\art\\output');
    expect(pathEl).not.toHaveAttribute('dir', 'rtl');

    const bottomRow = screen.getByRole('group', { name: 'View' }).parentElement?.parentElement;
    expect(bottomRow?.className).not.toContain('overflow-hidden');
    expect(screen.getByText('Keep')).toBeInTheDocument();
    expect(screen.getByText('Trash')).toBeInTheDocument();
    expect(container.querySelector('[dir="rtl"]')).toBeNull();
  });
});
