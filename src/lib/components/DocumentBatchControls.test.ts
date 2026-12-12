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
import type {
	DocumentBatchPreview,
	DocumentBatchReport,
} from '#lib/types/documents.js';
import type { OcrSettings } from '#lib/types/ocr.js';
import DocumentBatchControls from './DocumentBatchControls.svelte';

const eligible = { selected: 2, eligible: 1 } satisfies DocumentBatchPreview;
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
	return { selection, collectionName, total: ids.length, disabled: false };
}

const reextract = () =>
	screen.getByRole('button', { name: 'Re-extract selected…' });
const trash = () => screen.getByRole('button', { name: 'Trash selected…' });

it.each([
	['filename query', { query: 'notes' }],
	['view', { includeTrashed: true }],
	['collection', { collectionId: 'other', collectionName: 'Other' }],
] as const)('discards a preview after the %s changes', async (_, nextScope) => {
	const preview = Promise.withResolvers<DocumentBatchPreview>();
	const ipc = vi.fn((command) => {
		if (command === 'preview_document_batch') return preview.promise;
		if (command === 'get_ocr_settings') return ocr;
	});
	mockIPC(ipc);
	const rendered = render(DocumentBatchControls, { props: listing() });
	await fireEvent.click(reextract());

	await rendered.rerender(listing(nextScope));
	await act(() => preview.resolve(eligible));

	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(ipc.mock.calls.map(([command]) => command)).not.toContain(
		'get_ocr_settings',
	);
	expect(reextract()).toBeEnabled();
});

it('discards a preview when the user starts changing the query before the listing reloads', async () => {
	const preview = Promise.withResolvers<DocumentBatchPreview>();
	mockIPC(() => preview.promise);
	const props = listing();
	const rendered = render(DocumentBatchControls, { props });
	await fireEvent.click(trash());

	await rendered.rerender({ disabled: true });
	await rendered.rerender({ disabled: false });
	await act(() => preview.reject('Previous listing is unavailable'));

	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	expect(screen.queryByRole('alert')).not.toBeInTheDocument();
	expect(trash()).toBeEnabled();
});

it('discards a preview if the scope changes while OCR settings load', async () => {
	const settings = Promise.withResolvers<OcrSettings>();
	const ipc = vi.fn((command) => {
		if (command === 'preview_document_batch') return eligible;
		if (command === 'get_ocr_settings') return settings.promise;
	});
	mockIPC(ipc);
	const rendered = render(DocumentBatchControls, { props: listing() });
	await fireEvent.click(reextract());
	expect(ipc.mock.calls.map(([command]) => command)).toContain(
		'get_ocr_settings',
	);

	await rendered.rerender(listing({ query: 'notes' }));
	await fireEvent.click(trash());
	const newDialog = await screen.findByRole('dialog', {
		name: 'Trash selected documents',
	});
	await act(() => settings.resolve(ocr));

	expect(screen.getByRole('dialog')).toBe(newDialog);
	expect(newDialog).toHaveTextContent('Filename search: “notes”');
});

it('confirms the original IDs and labels their scope if the listing changes after opening', async () => {
	const ipc = vi.fn((command) => {
		if (command === 'preview_document_batch') return eligible;
		if (command === 'trash_documents')
			return { completed: 2, skipped: 0, failed: 0 };
	});
	mockIPC(ipc);
	const rendered = render(DocumentBatchControls, {
		props: listing({ includeTrashed: true }),
	});
	await fireEvent.click(trash());
	const dialog = await screen.findByRole('dialog', {
		name: 'Trash selected documents',
	});
	await rendered.rerender(
		listing({
			collectionId: 'invoices',
			collectionName: 'Invoices',
			query: 'notes',
			ids: ['doc3'],
		}),
	);

	expect(dialog).toHaveTextContent(
		'“Research” · All documents · Filename search: “survey”',
	);
	expect(dialog).toHaveTextContent(
		'2 selected, 1 eligible now; this count may change.',
	);
	await fireEvent.click(
		within(dialog).getByRole('button', { name: 'Trash documents' }),
	);
	expect(ipc).toHaveBeenCalledWith('trash_documents', {
		collectionId: 'research',
		documentIds: ['doc1', 'doc2'],
	});
	expect(
		await screen.findByText(/Trash in “Research”: 2 completed/),
	).toBeVisible();
});

it('keeps a run and its report across unmounts without blocking another collection', async () => {
	const report = Promise.withResolvers<DocumentBatchReport>();
	const ipc = vi.fn((command) => {
		if (command === 'preview_document_batch') return eligible;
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
