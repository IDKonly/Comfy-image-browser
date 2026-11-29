import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { WildcardTools } from '../../WildcardTools';
import { ToolkitPanel } from '../../toolkit/ToolkitPanel';

const mocks = vi.hoisted(() => ({
  getSettings: vi.fn(),
  patchSettings: vi.fn(),
  runWorkshopBatch: vi.fn(),
  tagDictStatus: vi.fn(),
  tagRuleCatalog: vi.fn(),
  listen: vi.fn(),
  showToast: vi.fn(),
  recombineLexiconCatalog: vi.fn(),
  recombineConflictRules: vi.fn(),
}));

vi.mock('../../../api', () => ({
  toBackendPath: (p: string) => p.replace(/\\/g, '/'),
  api: {
    getSettings: (...args: any[]) => mocks.getSettings(...args),
    patchSettings: (...args: any[]) => mocks.patchSettings(...args),
    runWorkshopBatch: (...args: any[]) => mocks.runWorkshopBatch(...args),
    tagDictStatus: (...args: any[]) => mocks.tagDictStatus(...args),
    tagRuleCatalog: (...args: any[]) => mocks.tagRuleCatalog(...args),
    tagDictClassify: vi.fn().mockResolvedValue([]),
    getTagCounts: vi.fn().mockResolvedValue({}),
    readFilterFile: vi.fn().mockResolvedValue(''),
    writeFilterFile: vi.fn().mockResolvedValue(undefined),
    generateWildcards: vi.fn().mockResolvedValue([]),
    compareTags: vi.fn().mockResolvedValue([]),
    scanPaths: vi.fn().mockResolvedValue([]),
    saveToFile: vi.fn(),
    computeReach: vi.fn().mockResolvedValue({}),
    recombineLexiconCatalog: (...args: any[]) => mocks.recombineLexiconCatalog(...args),
    recombineConflictRules: (...args: any[]) => mocks.recombineConflictRules(...args),
  },
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: any[]) => mocks.listen(...args),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(),
  save: vi.fn(),
  confirm: vi.fn(),
}));

vi.mock('../../Toast', () => ({
  useToast: () => ({ showToast: mocks.showToast }),
}));

describe('Workshop Batch mode absorption & ToolkitPanel Pipeline removal', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.listen.mockResolvedValue(() => {});
    mocks.tagDictStatus.mockResolvedValue({
      installed: true, path: 'danbooru.csv', tagCount: 100, aliasCount: 0, updatedAt: null, sourceUrl: '',
    });
    mocks.tagRuleCatalog.mockResolvedValue({ categories: [], identityGroups: [], facets: [] });
    mocks.recombineLexiconCatalog.mockResolvedValue({ components: [], dictInstalled: true });
    mocks.recombineConflictRules.mockResolvedValue([]);
    mocks.getSettings.mockResolvedValue({
      workshop: { threshold: 0.5, recursive: false, filterSavedAt: 1, filter: {} },
      classifier: { subsets: [], wordGroups: [], registers: [], presets: {} },
      pipeline: {
        sourceFolder: 'C:/src',
        outputFolder: 'C:/out',
        recursive: false,
        presetName: 'default',
        workshopThreshold: 0.5,
        autoRunOnScan: false,
        removeDuplicates: true,
        separationMode: 'all',
        datePrefix: true,
        saveRaw: false,
      },
    });
    mocks.patchSettings.mockResolvedValue({});
    mocks.runWorkshopBatch.mockResolvedValue({
      totalLines: 12,
      cleanedLines: 10,
      savedFiles: ['C:/out/261130_all_Tags.txt'],
      laneCounts: null,
      registerCounts: null,
    });
  });

  it('WildcardTools toggles between Interactive and Batch modes and runs api.runWorkshopBatch', async () => {
    render(
      <WildcardTools
        onClose={vi.fn()}
        images={[]}
        currentIndex={0}
        batchRange={null}
      />,
    );

    const interactiveTab = screen.getByRole('tab', { name: 'Interactive' });
    const batchTab = screen.getByRole('tab', { name: 'Batch' });
    expect(interactiveTab).toHaveAttribute('aria-selected', 'true');
    expect(batchTab).toHaveAttribute('aria-selected', 'false');

    fireEvent.click(batchTab);
    expect(batchTab).toHaveAttribute('aria-selected', 'true');

    const runBtn = await screen.findByRole('button', { name: /Run batch/i });
    await waitFor(() => expect(runBtn).not.toBeDisabled());
    fireEvent.click(runBtn);

    await waitFor(() => {
      expect(mocks.runWorkshopBatch).toHaveBeenCalledWith(
        expect.objectContaining({
          sourceFolder: 'C:/src',
          outputFolder: 'C:/out',
          presetName: 'default',
        }),
      );
    });
    expect(await screen.findByText(/12 → 10 prompts → 1 files/)).toBeInTheDocument();
    expect(screen.getByText('261130_all_Tags.txt')).toBeInTheDocument();
  });

  it('ToolkitPanel removes Pipeline tab and defaults to Recombiner', () => {
    render(<ToolkitPanel onClose={vi.fn()} />);

    expect(screen.queryByRole('tab', { name: /Pipeline/i })).toBeNull();
    expect(screen.getByRole('tab', { name: 'Recombiner' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('tab', { name: 'AI Composer' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Converter' })).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Shrink' })).toBeInTheDocument();
  });
});
