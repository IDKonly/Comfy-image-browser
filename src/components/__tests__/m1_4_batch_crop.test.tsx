import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { BatchCropModule } from '../BatchCropModule';
import { SelectionActionBar } from '../batchcrop/SelectionActionBar';
import { CropToolbar } from '../batchcrop/CropToolbar';

vi.mock('../../api/settings', () => ({
  settingsStore: {
    get: vi.fn().mockResolvedValue(null),
    set: vi.fn().mockResolvedValue(undefined),
    save: vi.fn().mockResolvedValue(undefined),
  },
}));

describe('M1.4 BatchCrop regressions', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('SelectionActionBar stops mousedown propagation so parent selection is not cleared', () => {
    const parentMouseDown = vi.fn();
    const onCopySize = vi.fn();
    const onDelete = vi.fn();

    render(
      <div onMouseDown={parentMouseDown}>
        <SelectionActionBar count={2} onCopySize={onCopySize} onDelete={onDelete} />
      </div>
    );

    const deleteBtn = screen.getByTitle('Delete Selected');
    fireEvent.mouseDown(deleteBtn);
    expect(parentMouseDown).not.toHaveBeenCalled();

    fireEvent.click(deleteBtn);
    expect(onDelete).toHaveBeenCalledTimes(1);
  });

  it('CropToolbar stops mousedown propagation and disables Save while saving', () => {
    const parentMouseDown = vi.fn();
    const noop = () => {};

    const { rerender } = render(
      <div onMouseDown={parentMouseDown}>
        <CropToolbar
          gridRows={2} setGridRows={noop}
          gridCols={2} setGridCols={noop}
          addGrid={noop} recentGrids={[[2, 2]]}
          lockedRatio={null} setLockedRatio={noop}
          customRatioW={1} setCustomRatioW={noop}
          customRatioH={1} setCustomRatioH={noop}
          applyRatio={noop} recentRatios={[[1, 1]]}
          snapEnabled={true} setSnapEnabled={noop}
          fillColor="#ffffff" setFillColor={noop}
          onSave={noop} onClose={noop}
          rectCount={3} saving={false}
        />
      </div>
    );

    fireEvent.mouseDown(screen.getByText('Free'));
    expect(parentMouseDown).not.toHaveBeenCalled();

    const saveBtn = screen.getByRole('button', { name: /Process Batch \(3\)/i });
    expect(saveBtn).not.toBeDisabled();

    rerender(
      <div onMouseDown={parentMouseDown}>
        <CropToolbar
          gridRows={2} setGridRows={noop}
          gridCols={2} setGridCols={noop}
          addGrid={noop} recentGrids={[[2, 2]]}
          lockedRatio={null} setLockedRatio={noop}
          customRatioW={1} setCustomRatioW={noop}
          customRatioH={1} setCustomRatioH={noop}
          applyRatio={noop} recentRatios={[[1, 1]]}
          snapEnabled={true} setSnapEnabled={noop}
          fillColor="#ffffff" setFillColor={noop}
          onSave={noop} onClose={noop}
          rectCount={3} saving={true}
        />
      </div>
    );

    const savingBtn = screen.getByRole('button', { name: /Processing…/i });
    expect(savingBtn).toBeDisabled();
  });

  it('preserves selection when clicking SelectionActionBar and prevents duplicate async saves', async () => {
    let resolveSave!: () => void;
    const onSave = vi.fn(() => new Promise<void>(r => { resolveSave = r; }));

    const { container } = render(
      <BatchCropModule src="asset://test.png" fileName="test.png" onClose={vi.fn()} onSave={onSave} />
    );

    const img = screen.getByAltText('Crop') as HTMLImageElement;
    Object.defineProperty(img, 'naturalWidth', { value: 1000, configurable: true });
    Object.defineProperty(img, 'naturalHeight', { value: 1000, configurable: true });
    Object.defineProperty(img, 'clientWidth', { value: 500, configurable: true });
    Object.defineProperty(img, 'clientHeight', { value: 500, configurable: true });
    img.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 500, right: 500, bottom: 500, x: 0, y: 0, toJSON: () => {} });
    fireEvent.load(img);

    // Overlay container must not have overflow-hidden so out-of-bounds fill boxes stay visible.
    const overlay = img.nextElementSibling as HTMLElement;
    expect(overlay.className).not.toContain('overflow-hidden');

    // Add a 1x1 grid so a rect exists.
    const numberInputs = container.querySelectorAll('input[type="number"]');
    fireEvent.change(numberInputs[0], { target: { value: '1' } });
    fireEvent.change(numberInputs[1], { target: { value: '1' } });
    fireEvent.click(screen.getByText('Add Grid'));

    // Select the created box by clicking it (cursor-move element).
    const box = container.querySelector('.cursor-move') as HTMLElement;
    expect(box).toBeTruthy();
    fireEvent.mouseDown(box, { clientX: 100, clientY: 100 });
    fireEvent.mouseUp(window);

    expect(screen.getByText('1 Selected')).toBeInTheDocument();

    // Clicking toolbar or SelectionActionBar Copy Size should NOT lose selection on mousedown.
    const copyBtn = screen.getByTitle('Copy Size');
    fireEvent.mouseDown(copyBtn);
    expect(screen.getByText('1 Selected')).toBeInTheDocument();
    fireEvent.click(copyBtn);
    expect(screen.getByText('1 Selected')).toBeInTheDocument();

    // Double-clicking Process Batch while async onSave is pending invokes onSave only once.
    const saveBtn = screen.getByRole('button', { name: /Process Batch \(1\)/i });
    fireEvent.click(saveBtn);
    fireEvent.click(saveBtn);
    expect(onSave).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button', { name: /Processing…/i })).toBeDisabled();

    await act(async () => {
      resolveSave();
    });
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /Process Batch \(1\)/i })).not.toBeDisabled();
    });
  });

  it('uses dragged activeRectId in multi-select and resizes both axes on t/b handles with lockedRatio', () => {
    const { container } = render(
      <BatchCropModule src="asset://test.png" fileName="test.png" onClose={vi.fn()} onSave={vi.fn()} />
    );

    const img = screen.getByAltText('Crop') as HTMLImageElement;
    Object.defineProperty(img, 'naturalWidth', { value: 1000, configurable: true });
    Object.defineProperty(img, 'naturalHeight', { value: 1000, configurable: true });
    Object.defineProperty(img, 'clientWidth', { value: 1000, configurable: true });
    Object.defineProperty(img, 'clientHeight', { value: 1000, configurable: true });
    img.getBoundingClientRect = () => ({ left: 0, top: 0, width: 1000, height: 1000, right: 1000, bottom: 1000, x: 0, y: 0, toJSON: () => {} });
    fireEvent.load(img);

    // Create 1x2 grid -> two 500x1000 boxes side-by-side.
    const numberInputs = container.querySelectorAll('input[type="number"]');
    fireEvent.change(numberInputs[0], { target: { value: '1' } });
    fireEvent.change(numberInputs[1], { target: { value: '2' } });
    fireEvent.click(screen.getByText('Add Grid'));

    const boxes = container.querySelectorAll('.cursor-move');
    expect(boxes.length).toBe(2);

    // Lock ratio to 1:1.
    fireEvent.click(screen.getByText('1:1'));

    // Select box 0 first, then Shift+select box 1 (so selectedIds = [box0, box1]).
    fireEvent.mouseDown(boxes[0], { clientX: 100, clientY: 100 });
    fireEvent.mouseUp(window);
    fireEvent.mouseDown(boxes[1], { clientX: 600, clientY: 100, shiftKey: true });
    fireEvent.mouseUp(window);

    // Drag the bottom ('b') handle of box 0 (NOT selectedIds[last] = box 1).
    const box0Handles = boxes[0].querySelectorAll('[style*="ns-resize"]');
    const bottomHandle = box0Handles[1] as HTMLElement; // 't' is index 0, 'b' is index 1
    fireEvent.mouseDown(bottomHandle, { clientX: 250, clientY: 1000 });
    fireEvent.mouseMove(window, { clientX: 250, clientY: 400 });
    fireEvent.mouseUp(window);

    // Box 0 height became 400 and lockedRatio 1:1 must resize its width to 400 too!
    const updatedBoxes = container.querySelectorAll('.cursor-move') as NodeListOf<HTMLElement>;
    expect(parseFloat(updatedBoxes[0].style.height)).toBe(400);
    expect(parseFloat(updatedBoxes[0].style.width)).toBe(400);
  });
});
