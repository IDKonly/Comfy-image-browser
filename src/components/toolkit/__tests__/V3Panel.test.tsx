import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { V3Panel } from '../V3Panel';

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
  dialogConfirm: vi.fn(),
  showToast: vi.fn(),
  getSettings: vi.fn(),
  patchSettings: vi.fn(),
  listen: vi.fn(),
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
  },
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: mocks.listen,
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: mocks.dialogOpen,
  save: vi.fn(),
  confirm: mocks.dialogConfirm,
}));

vi.mock('../../Toast', () => ({
  useToast: () => ({ showToast: mocks.showToast }),
}));

vi.mock('../WorkshopFilterLink', () => ({
  useWorkshopExclusions: () => ({ tags: ['watermark'] }),
  withExtraTags: (list: string[], extra: string[]) => [...list, ...extra],
  WorkshopFilterToggle: ({ value, onToggle }: { value: boolean; onToggle: () => void }) => (
    <button role="switch" aria-label="Workshop filter" aria-checked={value} onClick={onToggle}>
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
    arm_stats: {
      exploit: { n: 100, k: 34 },
      explore_ts: { n: 50, k: 18 },
    },
  },
  folders: [
    {
      path: 'E:/output/2026-11-08',
      label: '2026-11-08',
      n_root: 60,
      n_keep: 8,
      n_trash: 2,
      done: false,
      marked_at: null,
      modified: 1700000000,
    },
  ],
  history: [],
};

describe('V3Panel', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.dialogConfirm.mockResolvedValue(true);
    mocks.getSettings.mockResolvedValue(null);
    mocks.patchSettings.mockResolvedValue({});
    mocks.v3Cancel.mockResolvedValue(undefined);
    mocks.listen.mockResolvedValue(() => {});
    mocks.v3Produce.mockResolvedValue(['1girl, solo, hatsune miku, outdoors, smile']);
    mocks.v3RetrainStatus.mockResolvedValue(sampleStatus);
    mocks.v3MarkSortedFolder.mockResolvedValue({ path: 'E:/output/2026-11-08', done: true });
    mocks.v3RetrainRun.mockResolvedValue({
      status: 'promoted',
      reasons: [],
      snapshot_dir: 'prev_20261129_1801',
      metrics: {
        dpo: { skipped: false, pref_acc: 0.64 },
        critic: { old_trash_auc: 0.84, new_trash_auc: 0.86 },
        gate: {
          base_sim: { unique_tag_ratio: 0.4, near_copy_rate: 0.08, mean_pred_trash: 0.02 },
          staged_sim: { unique_tag_ratio: 0.42, near_copy_rate: 0.05, mean_pred_trash: 0.017 },
        },
      },
    });
    mocks.v3RetrainRollback.mockResolvedValue({
      status: 'rolled_back',
      restored: 'prev_20261104_0958',
      backup: 'prev_before_rollback_1',
    });
    mocks.v3ComfyStatus.mockResolvedValue({
      reachable: true,
      url: 'http://127.0.0.1:8188',
      running: 0,
      pending: 0,
      default_template_ready: true,
    });
    mocks.v3ComfySend.mockResolvedValue({
      queued: 1,
      failed: 0,
      total: 1,
      subfolder: 'auto screening/v3auto/2026-11-29',
      url: 'http://127.0.0.1:8188',
      prompt_ids: ['pid-1'],
      errors: [],
    });
  });

  it('passes character lock, explore, and antiNear to v3Produce', async () => {
    render(<V3Panel />);
    const charInput = screen.getByLabelText('Character') as HTMLInputElement;
    fireEvent.change(charInput, { target: { value: 'hatsune miku, aqua hair' } });
    fireEvent.click(screen.getByText('Generate 200 prompts'));

    await waitFor(() => {
      expect(mocks.v3Produce).toHaveBeenCalledWith(
        200,
        0.5,
        0.15,
        true,
        { character: 'hatsune miku, aqua hair', must: '', ban: '', boost: '' },
        '',
      );
    });
    expect(await screen.findByText('1girl, solo, hatsune miku, outdoors, smile')).toBeInTheDocument();
  });

  it('loads Self-Improve tab, marks folders, triggers retrain gate, and rolls back', async () => {
    render(<V3Panel />);
    fireEvent.click(screen.getByRole('tab', { name: 'Self-Improve' }));

    expect(await screen.findByText('2026-11-08')).toBeInTheDocument();

    const cb = screen.getByLabelText('Mark 2026-11-08 sorted') as HTMLInputElement;
    expect(cb.checked).toBe(false);
    fireEvent.click(cb);
    await waitFor(() => {
      expect(mocks.v3MarkSortedFolder).toHaveBeenCalledWith('E:/output/2026-11-08', true, '');
    });

    fireEvent.click(screen.getByText('Retrain & Verify'));
    expect(await screen.findByText('promoted')).toBeInTheDocument();
    expect(screen.getByText(/0\.84 → 0\.86/)).toBeInTheDocument();

    fireEvent.click(screen.getByText('Rollback'));
    await waitFor(() => {
      expect(mocks.v3RetrainRollback).toHaveBeenCalledWith('prev_20261104_0958', '');
    });
  });

  it('sends generated prompts manually and supports Auto-send after generate', async () => {
    render(<V3Panel />);
    expect(await screen.findByText('ComfyUI: Ready (idle)')).toBeInTheDocument();

    fireEvent.click(screen.getByText('Generate 200 prompts'));
    expect(await screen.findByText('1girl, solo, hatsune miku, outdoors, smile')).toBeInTheDocument();
    expect(mocks.v3ComfySend).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: /Send to ComfyUI/i }));
    await waitFor(() => {
      expect(mocks.v3ComfySend).toHaveBeenCalledWith(
        ['1girl, solo, hatsune miku, outdoors, smile'],
        {
          url: 'http://127.0.0.1:8188',
          template: '',
          subfolder: 'auto screening/v3auto/{date}',
          width: null,
          height: null,
        },
        '',
      );
    });

    mocks.v3ComfySend.mockClear();
    fireEvent.click(screen.getByRole('switch', { name: 'Auto-send after generate' }));
    fireEvent.click(screen.getByText('Generate & Send 200'));
    await waitFor(() => {
      expect(mocks.v3ComfySend).toHaveBeenCalledTimes(1);
    });
  });
});
