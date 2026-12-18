import {
	act,
	fireEvent,
	render,
	screen,
	within,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { expect, it, vi } from 'vitest';
import { createDocumentSelection } from '#lib/document-selection.svelte.js';
import { observePipelineProgress } from '#lib/invalidation.js';
import { reextracting } from '../../tests/fixtures/pipeline';
import type { OcrSettings } from '#lib/types/ocr.js';
import DocumentBatchControls from './DocumentBatchControls.svelte';

const ocr: OcrSettings = {
	preferences: {
		engine: 'automatic',
		languages: ['eng'],
		tessdata: 'fast',
		paddle_model: null,
		detect_page_orientation: false,
	},
	tesseract_languages: ['eng'],
	paddle_languages: ['eng'],
};

function listing({
	collectionId = 'research',
	collectionName = 'Research',
	query = 'survey',
	trashed = false,
	ids = ['doc1', 'doc2'],
} = {}) {
	const selection = createDocumentSelection(collectionId, trashed, query);
	for (const id of ids) selection.set(id, true);
	return {
		selection,
		collectionName,
		total: ids.length,
		summary: '2 matching documents',
		disabled: false,
		selectAllDisabled: false,
		focusSearch: vi.fn(),
	};
}

const reextract = () => screen.getByRole('button', { name: 'Re-extract…' });
const trash = () => screen.getByRole('button', { name: 'Move to Trash' });

it('keeps the selection available for retry if bulk restore fails', async () => {
	mockIPC((command) => {
		if (command === 'restore_documents') throw new Error('not writable');
	});
	render(DocumentBatchControls, { props: listing({ trashed: true }) });
	const restore = screen.getByRole('button', { name: 'Restore' });
	await fireEvent.click(restore);
	expect(await screen.findByRole('alert')).toHaveTextContent('not writable');
	expect(restore).toBeEnabled();
	expect(screen.getByText('2 selected')).toBeVisible();
});

it('can cancel while OCR settings load without a late response reopening the dialog', async () => {
	const settings = Promise.withResolvers<OcrSettings>();
	const ipc = vi.fn((command) => {
		if (command === 'get_ocr_settings') return settings.promise;
	});
	mockIPC(ipc);
	render(DocumentBatchControls, { props: listing() });
	await fireEvent.click(reextract());
	const dialog = within(
		screen.getByRole('dialog', { name: 'Re-extract selected documents' }),
	);
	expect(dialog.getByText('Loading OCR settings…')).toBeVisible();
	expect(
		dialog.queryByRole('button', { name: 'Re-extract' }),
	).not.toBeInTheDocument();
	await fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

	await act(() => settings.resolve(ocr));
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(reextract()).toBeEnabled();
	expect(ipc.mock.calls.map(([command]) => command)).toEqual([
		'get_ocr_settings',
	]);
});

it('shows a settings failure in the open dialog and allows cancelling', async () => {
	const settings = Promise.withResolvers<OcrSettings>();
	const ipc = vi.fn((command) => {
		if (command === 'get_ocr_settings') return settings.promise;
	});
	mockIPC(ipc);
	render(DocumentBatchControls, { props: listing() });
	await fireEvent.click(reextract());
	const dialog = within(
		screen.getByRole('dialog', { name: 'Re-extract selected documents' }),
	);
	await act(() => settings.reject('OCR preferences are unavailable'));

	expect(dialog.getByRole('alert')).toHaveTextContent(
		'Couldn’t load OCR settings: OCR preferences are unavailable',
	);
	expect(
		dialog.queryByRole('button', { name: 'Re-extract' }),
	).not.toBeInTheDocument();
	await fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(reextract()).toBeEnabled();
	expect(ipc.mock.calls.map(([command]) => command)).toEqual([
		'get_ocr_settings',
	]);
});

it('re-extracts the original IDs if the listing changes while settings are loading', async () => {
	const settings = Promise.withResolvers<OcrSettings>();
	const ipc = vi.fn((command) => {
		if (command === 'get_ocr_settings') return settings.promise;
		if (command === 'reextract_documents') return null;
	});
	mockIPC(ipc);
	const rendered = render(DocumentBatchControls, { props: listing() });
	await fireEvent.click(reextract());
	const dialog = screen.getByRole('dialog', {
		name: 'Re-extract selected documents',
	});
	await rendered.rerender(
		listing({
			collectionId: 'invoices',
			collectionName: 'Invoices',
			trashed: true,
			query: 'notes',
			ids: ['doc3'],
		}),
	);
	await act(() => settings.resolve(ocr));

	expect(dialog).toHaveTextContent(
		'Re-extract 2 selected documents in “Research”?',
	);
	expect(dialog).toHaveTextContent('Search: “survey”');
	await fireEvent.click(
		within(dialog).getByRole('button', { name: 'Re-extract' }),
	);
	expect(ipc).toHaveBeenCalledWith('reextract_documents', {
		collectionId: 'research',
		documentIds: ['doc1', 'doc2'],
		preferences: ocr.preferences,
	});
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
});

it('uses the collection’s pipeline activity across unmounts without blocking another collection', async () => {
	const research = { collectionId: 'long-run' };
	const first = render(DocumentBatchControls, { props: listing(research) });
	const progress = reextracting(research.collectionId, 2);
	await act(() => observePipelineProgress(progress));
	expect(reextract()).toBeDisabled();
	first.unmount();

	const returned = render(DocumentBatchControls, { props: listing(research) });
	expect(reextract()).toBeDisabled();
	expect(trash()).toBeDisabled();
	await returned.rerender(listing({ collectionId: 'independent' }));
	expect(reextract()).toBeEnabled();
	expect(trash()).toBeEnabled();
	await act(() =>
		observePipelineProgress({
			...progress,
			revision: 2,
			active: false,
			reextraction: { ...progress.reextraction, active: false, done: 2 },
		}),
	);
	await returned.rerender(listing(research));
	expect(reextract()).toBeEnabled();
});
