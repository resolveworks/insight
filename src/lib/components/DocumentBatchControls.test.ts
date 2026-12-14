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
	},
	tesseract_languages: ['eng'],
	paddle_languages: ['eng'],
};

function listing({
	collectionId = 'research',
	collectionName = 'Research',
	query = 'survey',
	includeTrashed = false,
	ids = ['doc1', 'doc2'],
} = {}) {
	const selection = createDocumentSelection(
		collectionId,
		includeTrashed,
		query,
	);
	for (const id of ids) selection.set(id, true);
	return {
		selection,
		collectionName,
		total: ids.length,
		disabled: false,
		selectAllDisabled: false,
	};
}

const reextract = () =>
	screen.getByRole('button', { name: 'Re-extract selected…' });
const trash = () => screen.getByRole('button', { name: 'Trash selected…' });

it('opens Trash immediately and cancels without calling the backend', async () => {
	const ipc = vi.fn();
	mockIPC(ipc);
	render(DocumentBatchControls, { props: listing({ includeTrashed: true }) });
	await fireEvent.click(trash());

	const dialog = screen.getByRole('dialog', {
		name: 'Trash selected documents',
	});
	expect(dialog).toHaveTextContent('Trash 2 selected documents in “Research”?');
	expect(dialog).toHaveTextContent('View: All · Filename search: “survey”');
	expect(dialog).toHaveTextContent('You can restore them from All.');
	expect(ipc).not.toHaveBeenCalled();

	await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(screen.getByText('2 selected')).toBeVisible();
	expect(ipc).not.toHaveBeenCalled();
});

it('can cancel while OCR settings load without a late response replacing another dialog', async () => {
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

	await fireEvent.click(trash());
	const trashDialog = screen.getByRole('dialog', {
		name: 'Trash selected documents',
	});
	await act(() => settings.resolve(ocr));
	expect(screen.getByRole('dialog')).toBe(trashDialog);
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
			includeTrashed: true,
			query: 'notes',
			ids: ['doc3'],
		}),
	);
	await act(() => settings.resolve(ocr));

	expect(dialog).toHaveTextContent(
		'Re-extract 2 selected documents in “Research”?',
	);
	expect(dialog).toHaveTextContent('View: Active · Filename search: “survey”');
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
			/Re-extraction in “Research”: 1 completed, 1 skipped, 0 failed/,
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
	const otherDialog = await screen.findByRole('dialog', {
		name: 'Trash selected documents',
	});
	await fireEvent.click(
		within(otherDialog).getByRole('button', { name: 'Trash documents' }),
	);
	expect(ipc).toHaveBeenCalledWith('trash_documents', {
		collectionId: 'independent',
		documentIds: ['doc1', 'doc2'],
	});
	expect(
		await screen.findByText(/Trash in “Other”: 1 completed/),
	).toBeVisible();
	returned.unmount();

	await act(() => report.resolve({ completed: 1, skipped: 0, failed: 1 }));
	render(DocumentBatchControls, { props: listing(research) });
	expect(
		await screen.findByText(
			/Re-extraction in “Research”: 1 completed, 0 skipped, 1 failed/,
		),
	).toBeVisible();
	expect(screen.queryByText(/Trash in “Other”/)).not.toBeInTheDocument();
	expect(reextract()).toBeEnabled();
});
