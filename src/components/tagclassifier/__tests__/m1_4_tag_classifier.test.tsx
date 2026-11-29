import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { LibraryView } from '../LibraryView';
import { OutputPanel } from '../OutputPanel';
import { getMergedTag } from '../classify';
import { TagClassifier } from '../../TagClassifier';
import { Subset, WordGroup } from '../types';

const mocks = vi.hoisted(() => ({
  storeGet: vi.fn(),
  storeSet: vi.fn(),
  storeSave: vi.fn(),
  dialogConfirm: vi.fn(),
  dialogSave: vi.fn(),
  fsExists: vi.fn(),
  fsReadDir: vi.fn(),
  fsReadTextFile: vi.fn(),
  fsWriteTextFile: vi.fn(),
  showToast: vi.fn(),
}));

vi.mock('@tauri-apps/plugin-fs', () => ({
  BaseDirectory: { AppData: 1 },
  exists: vi.fn(),
  mkdir: vi.fn(),
  readDir: vi.fn().mockResolvedValue([]),
  readTextFile: vi.fn(),
  writeTextFile: vi.fn(),
  remove: vi.fn(),
}));

vi.mock('../browserFallback', () => ({
  isTauri: false,
  classifierStore: {
    get: mocks.storeGet,
    set: mocks.storeSet,
    save: mocks.storeSave,
  },
  dialogOpen: vi.fn(),
  dialogSave: mocks.dialogSave,
  dialogConfirm: mocks.dialogConfirm,
  fsExists: mocks.fsExists,
  fsMkdir: vi.fn(),
  fsReadDir: mocks.fsReadDir,
  fsReadTextFile: mocks.fsReadTextFile,
  fsWriteTextFile: mocks.fsWriteTextFile,
  fsRemove: vi.fn(),
  tauriInvokeMock: vi.fn(),
  migrateClassifierSettings: vi.fn().mockResolvedValue(undefined),
  rescueStrandedBrowserConfig: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('../../../store/useAppStore', () => ({
  useAppStore: (sel: any) => sel({
    folderPath: 'E:/imgs',
    recursive: false,
    images: [],
    workshopFilter: {},
  }),
}));

vi.mock('../../../api', () => ({
  api: {
    classifyPromptsCommand: vi.fn().mockResolvedValue([]),
    classifyRegistersCommand: vi.fn().mockResolvedValue([]),
  },
}));

vi.mock('../../Toast', () => ({
  useToast: () => ({ showToast: mocks.showToast }),
}));

describe('M1.4 TagClassifier, LibraryView, classify & OutputPanel fixes', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.dialogConfirm.mockResolvedValue(true);
    mocks.dialogSave.mockResolvedValue('out.txt');
    mocks.fsExists.mockResolvedValue(true);
    mocks.fsReadDir.mockResolvedValue([{ name: 'custom.json' }]);
    mocks.fsReadTextFile.mockResolvedValue(JSON.stringify({
      subsets: [{ id: 10, name: 'CustomGroup', keywords: ['dress'], excludeKeywords: [] }],
      wordGroups: [],
      registers: [],
    }));
    mocks.storeGet.mockImplementation(async (k: string) => {
      if (k === 'subsets') {
        return [
          { id: 1, name: 'First', keywords: ['solo'], excludeKeywords: [] },
          { id: 2, name: 'Second', keywords: [], excludeKeywords: [] },
        ];
      }
      if (k === 'wordGroups') return [];
      if (k === 'registers') return [];
      if (k === 'last_preset') return 'default';
      return null;
    });
  });

  it('LibraryView varStem does not let {color} light up unrelated tags and checks claimedUpstream case-insensitively', () => {
    const subsets: Subset[] = [
      { id: 1, name: 'Upstream', keywords: ['solo'], excludeKeywords: [] },
      { id: 2, name: 'Target', keywords: ['{color}', '{color}  dress'], excludeKeywords: [] },
    ];
    render(
      <LibraryView
        subsets={subsets}
        uniqueTags={['Solo', 'smile', 'red dress', '{color}']}
        dictActiveSubsetId={2}
        dictActionMode="include"
        tagSearchQuery=""
        onSelectSubset={vi.fn()}
        onActionModeChange={vi.fn()}
        onSearchChange={vi.fn()}
        onToggleTag={vi.fn()}
      />,
    );

    const smileBtn = screen.getByRole('button', { name: /Toggle tag smile/i });
    expect(smileBtn.className).not.toContain('bg-tint-info');

    const redDressBtn = screen.getByRole('button', { name: /Toggle tag red dress/i });
    expect(redDressBtn.className).toContain('bg-tint-info');

    const soloBtn = screen.getByRole('button', { name: /Toggle tag Solo/i });
    expect(soloBtn.getAttribute('aria-label')).toContain('Already claimed upstream by "Upstream"');
  });

  it('classify.ts WeakMap cache returns identical results across calls and updates on new array', () => {
    const groups1: WordGroup[] = [{ id: 1, name: 'color', words: ['blue', 'dark blue'] }];
    expect(getMergedTag('dark blue dress', groups1)).toBe('{color} dress');
    expect(getMergedTag('blue hat', groups1)).toBe('{color} hat');

    const groups2: WordGroup[] = [{ id: 1, name: 'color', words: ['red'] }];
    expect(getMergedTag('blue hat', groups2)).toBe('blue hat');
    expect(getMergedTag('red hat', groups2)).toBe('{color} hat');
  });

  it('OutputPanel uses bg-tint-info and accessible button header', () => {
    const onToggle = vi.fn();
    render(
      <OutputPanel
        hasProcessed={true}
        fullResults={[{ lineIndex: 1, data: [{ id: 1, name: 'Chars', matches: ['1girl'] }] }]}
        subsets={[{ id: 1, name: 'Chars', keywords: ['1girl'], excludeKeywords: [] }]}
        lines={['1girl']}
        expandedLines={new Set()}
        removeDuplicates={false}
        onExportAll={vi.fn()}
        onExportSubset={vi.fn()}
        onExportUnclassified={vi.fn()}
        onToggleExpanded={onToggle}
        onRemoveDuplicatesChange={vi.fn()}
      />,
    );

    const badge = screen.getByText('Chars', { selector: 'span' });
    expect(badge.className).toContain('bg-tint-info');
    expect(badge.className).not.toContain('bg-blue-955/30');

    const headerBtn = screen.getByRole('button', { expanded: false });
    fireEvent.click(headerBtn);
    expect(onToggle).toHaveBeenCalledWith(1);
  });

  it('TagClassifier resets dictActiveSubsetId on active subset deletion and does not crash on Library tag click', async () => {
    render(<TagClassifier onClose={vi.fn()} initialData="1girl, smile" />);
    await screen.findByText('First');

    // Delete the active subset ('First')
    const deleteButtons = screen.getAllByTitle('Delete group');
    fireEvent.click(deleteButtons[0]);

    fireEvent.click(screen.getByRole('button', { name: /Library/i }));
    fireEvent.click(screen.getByRole('button', { name: /Toggle tag smile/i }));

    expect(mocks.storeSet).toHaveBeenCalledWith(
      'subsets',
      expect.arrayContaining([expect.objectContaining({ id: 2, keywords: ['smile'] })]),
    );
  });

  it('TagClassifier clamps currentIndex on empty initialData insert/edit and confirms dirty preset switch', async () => {
    render(<TagClassifier onClose={vi.fn()} initialData="" />);
    const textarea = await screen.findByLabelText('Active prompt line') as HTMLTextAreaElement;

    fireEvent.click(screen.getByRole('button', { name: 'Insert line' }));
    fireEvent.change(textarea, { target: { value: '1girl, solo' } });
    expect(textarea.value).toBe('1girl, solo');

    // Dirty the rules by toggling a tag in Library, then cancel preset switch
    fireEvent.click(screen.getByRole('button', { name: /Library/i }));
    fireEvent.click(screen.getByRole('button', { name: /Toggle tag solo/i }));

    mocks.dialogConfirm.mockResolvedValueOnce(false);
    const select = screen.getByLabelText('Preset configuration') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: 'custom' } });
    await waitFor(() => expect(mocks.dialogConfirm).toHaveBeenCalled());
    expect(select.value).toBe('default');

    // Confirm switch -> loads custom without overwriting default in classifierStore
    mocks.storeSet.mockClear();
    mocks.dialogConfirm.mockResolvedValueOnce(true);
    fireEvent.change(select, { target: { value: 'custom' } });
    await waitFor(() => expect(select.value).toBe('custom'));
    expect(mocks.storeSet).not.toHaveBeenCalledWith(
      'subsets',
      expect.arrayContaining([expect.objectContaining({ name: 'CustomGroup' })]),
    );
  });

  it('TagClassifier filters blank lines on export even when removeDuplicates is false', async () => {
    render(<TagClassifier onClose={vi.fn()} initialData={'1girl\nblue sky'} />);
    await screen.findByLabelText('Active prompt line');

    // Run compilation (line 1 matches First via '1girl' if keyword added, or goes to Unclassified)
    fireEvent.click(screen.getByRole('button', { name: /Compile/i }));
    await waitFor(() => expect(mocks.fsWriteTextFile).not.toHaveBeenCalled());
    await screen.findByText('2 records');

    // Export First (neither line matches 'solo', so all lines are blank -> exported file should be empty)
    fireEvent.click(screen.getByRole('button', { name: 'Export group First' }));
    await waitFor(() => expect(mocks.fsWriteTextFile).toHaveBeenCalledWith('out.txt', ''));
  });
});
