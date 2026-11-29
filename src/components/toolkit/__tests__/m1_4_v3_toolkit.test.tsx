import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { V3Panel } from '../V3Panel';
import { MoreRows, LIST_RENDER_CAP } from '../fields';
import { ShrinkPanel } from '../ShrinkPanel';
import { ConverterPanel } from '../ConverterPanel';
import { RecombinerPanel } from '../RecombinerPanel';

const mocks = vi.hoisted(() => ({
  v3Produce: vi.fn(),
  v3Cancel: vi.fn(),
  v3RetrainStatus: vi.fn(),
  v3MarkSortedFolder: vi.fn(),
  v3RetrainRun: vi.fn(),
  v3RetrainRollback: vi.fn(),
  v3ComfyStatus: vi.fn(),
  v3ComfySend: vi.fn(),
  dialogOpen: vi.fn(),
  dialogSave: vi.fn(),
  dialogConfirm: vi.fn(),
  showToast: vi.fn(),
  getSettings: vi.fn(),
  patchSettings: vi.fn(),
  listen: vi.fn(),
  shrinkMetadata: vi.fn(),
  convertToWebp: vi.fn(),
  convertToPng: vi.fn(),
  scanPaths: vi.fn(),
  recombineLexiconCatalog: vi.fn(),
  recombineConflictRules: vi.fn(),
  recombineExportRules: vi.fn(),
  workshopExclusions: {
    tags: ['watermark', 'Signature'],
    words: [],
    exceptions: ['signature'],
  },
}));

vi.mock('../../../api/v3', () => ({
  v3Produce: mocks.v3Produce,
  v3Cancel: mocks.v3Cancel,
  v3RetrainStatus: mocks.v3RetrainStatus,
  v3MarkSortedFolder: mocks.v3MarkSortedFolder,
  v3RetrainRun: mocks.v3RetrainRun,
  v3RetrainRollback: mocks.v3RetrainRollback,
  v3ComfyStatus: mocks.v3ComfyStatus,
  v3ComfySend: mocks.v3ComfySend,
}));

vi.mock('../../../api', () => ({
  api: {
    saveToFile: vi.fn(),
    getSettings: mocks.getSettings,
    patchSettings: mocks.patchSettings,
    scanPaths: mocks.scanPaths,
    shrinkMetadata: mocks.shrinkMetadata,
    convertToWebp: mocks.convertToWebp,
    convertToPng: mocks.convertToPng,
    recombineLexiconCatalog: mocks.recombineLexiconCatalog,
    recombineConflictRules: mocks.recombineConflictRules,
    recombineExportRules: mocks.recombineExportRules,
  },
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: mocks.listen,
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: mocks.dialogOpen,
  save: mocks.dialogSave,
  confirm: mocks.dialogConfirm,
}));

vi.mock('../../Toast', () => ({
  useToast: () => ({ showToast: mocks.showToast }),
}));

vi.mock('../WorkshopFilterLink', () => ({
  useWorkshopExclusions: () => mocks.workshopExclusions,
  withExtraTags: (list: string[], extra: string[]) => {
    const seen = new Set(list.map(t => t.toLowerCase()));
    return [...list, ...extra.filter(t => !seen.has(t.toLowerCase()) && seen.add(t.toLowerCase()))];
  },
  WorkshopFilterToggle: ({ value, onToggle }: { value: boolean; onToggle: () => void }) => (
    <button role="switch" aria-label="Also apply the Workshop filter" aria-checked={value} onClick={onToggle}>
      toggle
    </button>
  ),
}));

const sampleStatus = {
  active_model: { at: '2026-11-29 18:00', loras: ['ts', 'keep', 'fail'] },
  snapshots: [{ name: 'prev_20261104_0958', created_at: 1700000000, has_critic: true }],
  policy: {
    exploit: { w_ts: 0.3, w_keep: 0.7, w_fail: 0.6, w_ml_step: 0.8, novel_bonus: 1.4 },
    explore_arms: {},
    arm_stats: {},
  },
  folders: [],
  history: [],
};

describe('M1.4 V3Panel & Toolkit fixes', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.listen.mockResolvedValue(() => {});
    mocks.getSettings.mockResolvedValue(null);
    mocks.patchSettings.mockResolvedValue({});
    mocks.v3Cancel.mockResolvedValue(undefined);
    mocks.dialogConfirm.mockResolvedValue(true);
    mocks.v3ComfyStatus.mockResolvedValue({
      reachable: false,
      url: 'http://127.0.0.1:8188',
      running: 0,
      pending: 0,
      default_template_ready: false,
      error: 'Connection refused on port 8188',
    });
    mocks.v3RetrainStatus.mockResolvedValue(sampleStatus);
    mocks.v3RetrainRollback.mockResolvedValue({ status: 'ok', restored: 'prev_20261104_0958', backup: 'b' });
    mocks.v3Produce.mockResolvedValue(['1girl, solo']);
    mocks.recombineLexiconCatalog.mockResolvedValue({ components: [], dictInstalled: true });
    mocks.recombineConflictRules.mockResolvedValue([]);
    mocks.recombineExportRules.mockResolvedValue({
      text: 'rule', rulesWritten: 1, lines: 1, skipped: [], coloursPatch: null,
    });
  });

  it('stops polling v3RetrainStatus when statusError occurs and allows manual refresh', async () => {
    mocks.v3RetrainStatus.mockRejectedValueOnce(new Error('python missing'));
    render(<V3Panel />);
    fireEvent.click(screen.getByRole('tab', { name: 'Self-Improve' }));

    expect(await screen.findByText('python missing')).toBeInTheDocument();
    expect(mocks.v3RetrainStatus).toHaveBeenCalledTimes(1);

    mocks.v3RetrainStatus.mockResolvedValueOnce(sampleStatus);
    fireEvent.click(screen.getByRole('button', { name: /Refresh$/i }));
    await waitFor(() => {
      expect(mocks.v3RetrainStatus).toHaveBeenCalledTimes(2);
    });
  });

  it('subtracts workshop.exceptions (case-insensitive) from workshop.tags before v3Produce ban', async () => {
    render(<V3Panel />);
    fireEvent.click(screen.getByRole('switch', { name: /Workshop filter/i }));
    fireEvent.click(screen.getByText('Generate 200 prompts'));

    await waitFor(() => {
      expect(mocks.v3Produce).toHaveBeenCalledWith(
        200, 0.5, 0.15, true,
        expect.objectContaining({ ban: 'watermark' }),
        '',
      );
    });
  });

  it('renders comfyStatus.error when ComfyUI is unreachable', async () => {
    render(<V3Panel />);
    expect(await screen.findByText('ComfyUI: Offline')).toBeInTheDocument();
    expect(screen.getByText('Connection refused on port 8188')).toBeInTheDocument();
  });

  it('requires confirm before rolling back snapshot', async () => {
    mocks.dialogConfirm.mockResolvedValueOnce(false);
    render(<V3Panel />);
    fireEvent.click(screen.getByRole('tab', { name: 'Self-Improve' }));
    expect(await screen.findByText(/prev_20261104_0958/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /Rollback/i }));
    await waitFor(() => expect(mocks.dialogConfirm).toHaveBeenCalledTimes(1));
    expect(mocks.v3RetrainRollback).not.toHaveBeenCalled();
  });

  it('supports client-side Cancel button, invokes backend v3Cancel, and ignores stale v3Produce completions', async () => {
    let resolveProduce!: (lines: string[]) => void;
    mocks.v3Produce.mockImplementationOnce(() => new Promise(res => { resolveProduce = res; }));

    render(<V3Panel />);
    fireEvent.click(screen.getByText('Generate 200 prompts'));

    const cancelBtn = await screen.findByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    expect(mocks.v3Cancel).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
    resolveProduce(['stale prompt should not appear']);
    await waitFor(() => {
      expect(screen.queryByText('stale prompt should not appear')).toBeNull();
    });
  });

  it('expands prompts 501+ via MoreRows Show next button', async () => {
    const many = Array.from({ length: LIST_RENDER_CAP + 5 }, (_, i) => `prompt_${i + 1}`);
    mocks.v3Produce.mockResolvedValueOnce(many);

    render(<V3Panel />);
    fireEvent.click(screen.getByText('Generate 200 prompts'));

    expect(await screen.findByText('prompt_500')).toBeInTheDocument();
    expect(screen.queryByText('prompt_501')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: /Show next 5/i }));
    expect(await screen.findByText('prompt_505')).toBeInTheDocument();
  });

  it('MoreRows supports optional onShowMore and step', () => {
    const onShowMore = vi.fn();
    render(<MoreRows total={520} shown={500} onShowMore={onShowMore} step={10} />);
    const btn = screen.getByRole('button', { name: 'Show next 10' });
    fireEvent.click(btn);
    expect(onShowMore).toHaveBeenCalledTimes(1);
  });

  it('RecombinerPanel shows Rarity floor in export mode when dictValidated, shows pasted-over-folder note, and passes enabledExtraRules', async () => {
    mocks.getSettings.mockResolvedValueOnce({
      recombiner: {
        sourceFolder: 'E:/imgs',
        pastedPrompts: '1girl, solo',
        exportColours: 'dictValidated',
        enabledExtraRules: ['extra_rule_1'],
      },
    });
    render(<RecombinerPanel />);
    expect(await screen.findByText(/source folder is ignored while this box is non-empty/i)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Export' }));
    expect(screen.getByLabelText('Rarity floor')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Build rules file' }));
    await waitFor(() => {
      expect(mocks.recombineExportRules).toHaveBeenCalledWith(
        expect.objectContaining({
          enabledExtraRules: ['extra_rule_1'],
        }),
      );
    });

    fireEvent.click(screen.getByRole('button', { name: 'All 52' }));
    expect(screen.queryByLabelText('Rarity floor')).toBeNull();
  });

  it('ConverterPanel uses api.convertToWebp instead of raw invoke', async () => {
    mocks.dialogOpen.mockResolvedValueOnce(['E:\\a\\img1.png']);
    mocks.convertToWebp.mockResolvedValueOnce({
      converted: ['E:/a/img1.webp'],
      skipped: [],
      errors: [],
    });

    render(<ConverterPanel />);
    fireEvent.click(screen.getByRole('button', { name: 'Files' }));
    await waitFor(() => expect(screen.getByText('img1.png')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: /Convert 1 file/i }));
    await waitFor(() => {
      expect(mocks.convertToWebp).toHaveBeenCalledWith(['E:/a/img1.png'], 85, false, false);
    });
  });

  it('ShrinkPanel preserves file queue on apply when errorCount > 0 and clears when errorCount === 0', async () => {
    mocks.dialogOpen.mockResolvedValue(['E:\\a\\one.png', 'E:\\a\\two.png']);
    render(<ShrinkPanel />);
    fireEvent.click(screen.getByRole('button', { name: 'Files' }));
    await waitFor(() => expect(screen.getByText('one.png')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'Apply' }));

    mocks.shrinkMetadata.mockResolvedValueOnce({
      scanned: 2, shrunk: 1, origBytes: 2000, newBytes: 1000,
      skipped: {}, errorCount: 1, errors: ['bad file'], warnings: [], samples: [],
    });
    fireEvent.click(screen.getByRole('button', { name: /Shrink 2 files/i }));
    await waitFor(() => expect(mocks.shrinkMetadata).toHaveBeenCalledTimes(1));
    expect(screen.getByText('one.png')).toBeInTheDocument();

    mocks.shrinkMetadata.mockResolvedValueOnce({
      scanned: 2, shrunk: 2, origBytes: 2000, newBytes: 1000,
      skipped: {}, errorCount: 0, errors: [], warnings: [], samples: [],
    });
    fireEvent.click(screen.getByRole('button', { name: /Shrink 2 files/i }));
    await waitFor(() => expect(screen.queryByText('one.png')).toBeNull());
  });
});
