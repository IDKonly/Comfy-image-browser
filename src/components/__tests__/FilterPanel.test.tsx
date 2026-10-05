import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { describe, it, expect, vi } from 'vitest';
import { FilterPanel } from '../FilterPanel';

vi.mock('../../api', () => ({
  api: {
    getFilterOptions: vi.fn().mockResolvedValue({ models: ['modelA', 'modelB'], samplers: ['euler', 'dpmpp_2m'] }),
  },
}));

describe('FilterPanel', () => {
  it('applies the option just picked, not the one before it', async () => {
    const onFilterChange = vi.fn();
    render(<FilterPanel folderPath="C:/out" active={{ model: '', sampler: '' }} onFilterChange={onFilterChange} onClose={() => {}} />);
    await waitFor(() => expect(screen.getByRole('option', { name: 'modelA' })).toBeInTheDocument());

    const [model, sampler] = screen.getAllByRole('combobox');
    fireEvent.change(model, { target: { value: 'modelA' } });
    expect(onFilterChange).toHaveBeenLastCalledWith({ model: 'modelA', sampler: '' });
    fireEvent.change(sampler, { target: { value: 'euler' } });
    expect(onFilterChange).toHaveBeenLastCalledWith({ model: 'modelA', sampler: 'euler' });
  });

  it('opens showing the filters already applied', async () => {
    render(<FilterPanel folderPath="C:/out" active={{ model: 'modelB', sampler: '' }} onFilterChange={() => {}} onClose={() => {}} />);
    await waitFor(() => expect(screen.getByRole('option', { name: 'modelB' })).toBeInTheDocument());
    expect((screen.getAllByRole('combobox')[0] as HTMLSelectElement).value).toBe('modelB');
  });
});
