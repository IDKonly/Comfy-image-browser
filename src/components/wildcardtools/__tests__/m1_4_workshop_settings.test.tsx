import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { WorkshopSettings } from '../WorkshopSettings';
import { WildcardTools } from '../../WildcardTools';
import { TagRefiner } from '../../TagRefiner';
import { DEFAULT_WORKSHOP_FILTER } from '../../../store/slices/workshopSlice';

const mocks = vi.hoisted(() => ({
  getTagCounts: vi.fn(),
  tagDictStatus: vi.fn(),
  tagRuleCatalog: vi.fn(),
  tagDictClassify: vi.fn(),
  scanPaths: vi.fn(),
  readFilterFile: vi.fn(),
  writeFilterFile: vi.fn(),
  getSettings: vi.fn(),
  patchSettings: vi.fn(),
  computeReach: vi.fn(),
  listen: vi.fn(),
  dialogOpen: vi.fn(),
  showToast: vi.fn(),
  targetPaths: [] as string[],
  filter: null as any,
  setTargetPaths: vi.fn(),
  setFilter: vi.fn(),
}));

vi.mock('../../../api', () => ({
  toBackendPath: (p: string) => p.replace(/\\/g, '/'),
  api: {
    getTagCounts: mocks.getTagCounts,
    tagDictStatus: mocks.tagDictStatus,
    tagRuleCatalog: mocks.tagRuleCatalog,
    tagDictClassify: mocks.tagDictClassify,
    scanPaths: mocks.scanPaths,
    readFilterFile: mocks.readFilterFile,
    writeFilterFile: mocks.writeFilterFile,
    getSettings: mocks.getSettings,
    patchSettings: mocks.patchSettings,
    computeReach: mocks.computeReach,
    runWorkshopBatch: vi.fn(),
    generateWildcards: vi.fn().mockResolvedValue([]),
    compareTags: vi.fn().mockResolvedValue([]),
    saveToFile: vi.fn(),
  },
}));

vi.mock('../../../store/useAppStore', async (importOriginal) => {
  const actual = await importOriginal<any>();
  return {
    ...actual,
    useAppStore: Object.assign(
      (sel: any) => sel({
        workshopTargetPaths: mocks.targetPaths,
        setWorkshopTargetPaths: mocks.setTargetPaths,
        workshopFilter: mocks.filter,
        setWorkshopFilter: mocks.setFilter,
      }),
      {
        getState: () => ({ workshopFilter: mocks.filter }),
      },
    ),
  };
});

vi.mock('@tauri-apps/api/event', () => ({ listen: mocks.listen }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: mocks.dialogOpen, save: vi.fn() }));
vi.mock('../../Toast', () => ({ useToast: () => ({ showToast: mocks.showToast }) }));

describe('M1.4 WorkshopSettings, WildcardTools & TagRefiner fixes', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.targetPaths = ['E:\\imgs\\a.png'];
    mocks.filter = {
      ...DEFAULT_WORKSHOP_FILTER,
      exact_match: ['hatsune miku'],
      partial_match: ['miku'],
      drop_categories: ['character'],
    };
    mocks.setTargetPaths.mockImplementation(p => { mocks.targetPaths = p; });
    mocks.setFilter.mockImplementation(f => { mocks.filter = f; });
    mocks.listen.mockResolvedValue(() => {});
    mocks.getSettings.mockResolvedValue({
      workshop: { threshold: 0.5, recursive: false, filterSavedAt: 1, filter: mocks.filter },
    });
    mocks.patchSettings.mockResolvedValue({});
    mocks.computeReach.mockResolvedValue({});
    mocks.tagDictStatus.mockResolvedValue({
      installed: true, path: 'danbooru.csv', tagCount: 1000, aliasCount: 0, updatedAt: null, sourceUrl: '',
    });
    mocks.tagRuleCatalog.mockResolvedValue({ categories: [], identityGroups: [], facets: [] });
    mocks.tagDictClassify.mockResolvedValue([]);
    mocks.getTagCounts.mockResolvedValue({ 'BlueHair': 3, 'smile': 2 });
    mocks.scanPaths.mockResolvedValue([{ path: 'E:\\imgs\\b.png', name: 'b.png', mtime: 1, size: 100 }]);
  });

  it('WorkshopSettings IntInput never emits NaN on empty input and reverts on blur', () => {
    const onFilterChange = vi.fn();
    render(
      <WorkshopSettings
        threshold={0.5}
        onThresholdChange={vi.fn()}
        filter={DEFAULT_WORKSHOP_FILTER}
        onFilterChange={onFilterChange}
      />,
    );

    const maxWords = screen.getByLabelText('Max words per tag') as HTMLInputElement;
    fireEvent.change(maxWords, { target: { value: '' } });
    expect(onFilterChange).not.toHaveBeenCalled();

    fireEvent.blur(maxWords);
    expect(maxWords.value).toBe('5');
    expect(onFilterChange).not.toHaveBeenCalled();

    fireEvent.change(maxWords, { target: { value: '7' } });
    expect(onFilterChange).toHaveBeenCalledWith(expect.objectContaining({ max_words: 7 }));
  });

  it('WildcardTools preserves case in inputTags and never prunes partial_match', async () => {
    mocks.tagDictClassify.mockImplementation(async (tags: string[]) =>
      tags.map(tag => ({
        tag,
        category: tag.includes('miku') ? 'character' : 'general',
        count: 500,
        identityGroup: null,
        facet: null,
      })),
    );

    render(
      <WildcardTools
        onClose={vi.fn()}
        images={[{ path: 'E:\\imgs\\viewer.png' }]}
        currentIndex={0}
        batchRange={null}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Exclusion filters/i }));
    expect(await screen.findByText('BlueHair')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Tag rules/i }));
    expect(await screen.findAllByLabelText('Rescan input tags')).toHaveLength(2);

    fireEvent.click(screen.getByRole('button', { name: /Prune covered entries/i }));
    await waitFor(() => {
      expect(mocks.setFilter).toHaveBeenCalledWith(
        expect.objectContaining({
          exact_match: [],
          partial_match: ['miku'],
        }),
      );
    });
  });

  it('WildcardTools normalizes imported paths and refreshes stale tagCounts on section open', async () => {
    const { rerender } = render(
      <WildcardTools
        onClose={vi.fn()}
        images={[{ path: 'E:\\imgs\\viewer.png' }]}
        currentIndex={0}
        batchRange={null}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Viewer/i }));
    expect(mocks.setTargetPaths).toHaveBeenCalledWith(['E:/imgs/a.png', 'E:/imgs/viewer.png']);

    rerender(
      <WildcardTools
        onClose={vi.fn()}
        images={[{ path: 'E:\\imgs\\viewer.png' }]}
        currentIndex={0}
        batchRange={null}
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: /Exclusion filters/i }));
    expect(await screen.findByText('BlueHair')).toBeInTheDocument();
    expect(mocks.getTagCounts).toHaveBeenCalledTimes(1);

    // Close, edit text input so tagCounts becomes stale, and reopen -> must rescan
    fireEvent.click(screen.getByRole('button', { name: /Exclusion filters/i }));
    fireEvent.click(screen.getByRole('tab', { name: /Text/i }));
    fireEvent.change(screen.getByPlaceholderText(/1girl, solo/i), { target: { value: '1girl, ExtraTag' } });
    fireEvent.click(screen.getByRole('button', { name: /Exclusion filters/i }));

    await waitFor(() => expect(mocks.getTagCounts).toHaveBeenCalledTimes(2));
    expect(await screen.findByText('ExtraTag')).toBeInTheDocument();
  });

  it('TagRefiner fetches facts when omitted and renders auto:* badges', async () => {
    mocks.tagDictClassify.mockResolvedValueOnce([
      { tag: 'hatsune miku', category: 'character', count: 1000, identityGroup: null, facet: null },
      { tag: 'rare tag', category: 'general', count: 5, identityGroup: null, facet: null },
    ]);

    render(
      <TagRefiner
        tagCounts={{ 'hatsune miku': 2, 'rare tag': 1 }}
        filter={{ ...DEFAULT_WORKSHOP_FILTER, drop_categories: ['character'], min_post_count: 50 }}
        onApply={vi.fn()}
        onClose={vi.fn()}
      />,
    );

    expect(await screen.findByText('auto:category')).toBeInTheDocument();
    expect(screen.getByText('auto:rare')).toBeInTheDocument();
  });
});
