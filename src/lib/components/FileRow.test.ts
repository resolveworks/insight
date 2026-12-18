import { fireEvent, render, screen } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import FileRow from './FileRow.svelte';

it('lets an unnamed file be deselected, but not selected individually', async () => {
	const onSelect = vi.fn();
	const row = render(FileRow, {
		props: {
			file: {
				id: 'unnamed',
				name: null,
				membership: null,
				imported_by: null,
				imported_at: null,
				status: { status: 'waiting_for_content' },
				partially_indexed: null,
			},
			collectionId: 'research',
			onMove: vi.fn(),
			selected: false,
			selectionDisabled: false,
			onSelect,
			rank: 0,
			total: 1,
			style: '',
			inert: false,
		},
	});
	const checkbox = screen.getByRole('checkbox', {
		name: 'Select File unnamed',
	});
	expect(checkbox).toBeDisabled();

	await row.rerender({ selected: true });
	expect(checkbox).toBeChecked();
	expect(checkbox).toBeEnabled();
	await fireEvent.click(checkbox);
	expect(onSelect).toHaveBeenCalledWith(false);

	await row.rerender({ selected: false });
	expect(checkbox).not.toBeChecked();
	expect(checkbox).toBeDisabled();
});
