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
import type { DocumentBatchReport } from '#lib/types/documents.js';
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
		if (command === 'reextract_documents')
			return { completed: 1, skipped: 1, failed: 0 };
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
	expect(
		await screen.findByText(
			/Re-extraction in “Research”: 1 completed, 1 skipped/,
		),
	).toBeVisible();
});

it('keeps a run and its report across unmounts without blocking another collection', async () => {
	const report = Promise.withResolvers<DocumentBatchReport>();
	const ipc = vi.fn((command) => {
		if (command === 'get_ocr_settings') return ocr;
		if (command === 'reextract_documents') return report.promise;
		if (command === 'trash_documents')
			return { completed: 1, skipped: 0, failed: 0 };
	});
	mockIPC(ipc);
	const research = { collectionId: 'long-run' };
	const first = render(DocumentBatchControls, { props: listing(research) });
	await fireEvent.click(reextract());
	const dialog = await screen.findByRole('dialog', {
		name: 'Re-extract selected documents',
	});
	await fireEvent.click(
		within(dialog).getByRole('button', { name: 'Re-extract' }),
	);
	await fireEvent.click(within(dialog).getByRole('button', { name: 'Close' }));
	first.unmount();

	const returned = render(DocumentBatchControls, { props: listing(research) });
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(screen.getByText(/Re-extracting in “Research”/)).toBeVisible();
	expect(reextract()).toBeDisabled();
	expect(trash()).toBeDisabled();

	await returned.rerender(
		listing({ collectionId: 'independent', collectionName: 'Other' }),
	);
	expect(
		screen.queryByText(/Re-extracting in “Research”/),
	).not.toBeInTheDocument();
	await fireEvent.click(trash());
	expect(ipc).toHaveBeenCalledWith('trash_documents', {
		collectionId: 'independent',
		documentIds: ['doc1', 'doc2'],
	});
	expect(await screen.findByText(/1 document moved to Trash/)).toBeVisible();
	returned.unmount();

	await act(() => report.resolve({ completed: 1, skipped: 0, failed: 1 }));
	render(DocumentBatchControls, { props: listing(research) });
	expect(
		await screen.findByText(
			/Re-extraction in “Research”: 1 completed, 1 failed/,
		),
	).toBeVisible();
	expect(screen.queryByText(/moved to Trash/)).not.toBeInTheDocument();
	expect(reextract()).toBeEnabled();
});
