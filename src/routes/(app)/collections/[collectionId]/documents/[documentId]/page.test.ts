import {
	act,
	cleanup,
	render,
	screen,
	waitFor,
	within,
} from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { goto, invalidate } from '$app/navigation';
import { page } from '$app/state';
import { formatTimestamp } from '#lib/format.js';
import { refreshCollection } from '#lib/invalidation.js';
import type {
	DocumentExtraction,
	DocumentMetadata,
	ExtractionHistoryEntry,
} from '#lib/types/documents.js';
import type { OcrSettings } from '#lib/types/ocr.js';
import { load } from './+page';
import DocumentPage from './+page@[collectionId].svelte';
import type { PageProps } from './$types';

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async () => () => {}),
}));

const params = { collectionId: 'col1', documentId: 'doc1' };
const readerPath = '/collections/col1/documents/doc1';
const ocrSettings: OcrSettings = {
	preferences: {
		engine: 'automatic',
		languages: ['eng'],
		tessdata: 'fast',
		paddle_model: null,
	},
	tesseract_languages: ['eng', 'deu'],
	paddle_languages: ['eng', 'deu'],
};
const metadata: DocumentMetadata = {
	name: 'notes.pdf',
	membership: { state: 'active' },
	imported_by: 'Reporter',
	imported_at: '2024-01-15T10:30:00Z',
};
const trashed: DocumentMetadata = {
	...metadata,
	membership: { state: 'trashed', by: 'Reporter', at: '2024-03-10T01:00:00Z' },
};

function extraction(
	markdown = '# Beginning\n\nFull **canonical** text.\n\n## End',
	overrides: Partial<DocumentExtraction> = {},
): DocumentExtraction {
	return {
		document_id: params.documentId,
		document: metadata,
		revision: currentEntry.revision,
		current_revision: currentEntry.revision,
		created_at: currentEntry.created_at,
		markdown,
		figures: [],
		diagnostics: {
			warnings: [{ source: 'pdf', message: 'A page has low contrast.' }],
		},
		...overrides,
	};
}

function serve(overrides: Record<string, (payload: unknown) => unknown> = {}) {
	const call = vi.fn((command: string, payload: unknown) => {
		if (Object.hasOwn(overrides, command)) return overrides[command](payload);
		switch (command) {
			case 'get_document':
				return metadata;
			case 'get_document_extraction':
				return extraction();
			case 'get_extraction_history':
				return [];
			case 'get_ocr_settings':
				return ocrSettings;
			case 'open_document_original':
				return undefined;
			default:
				throw new Error(`Unexpected command ${command}`);
		}
	});
	mockIPC(call);
	return call;
}

async function loadData(query = '', target = params) {
	const { collectionId, documentId } = target;
	page.url = new URL(
		`/collections/${collectionId}/documents/${documentId}${query}`,
		'http://localhost',
	);
	const depends = vi.fn();
	const data = (await load({
		params: target,
		url: page.url,
		depends,
	} as unknown as Parameters<typeof load>[0])) as PageProps['data'];
	return { data, depends };
}

async function openReader(query = '') {
	const { data, depends } = await loadData(query);
	return { depends, ...render(DocumentPage, { props: { data, params } }) };
}

beforeEach(() => {
	page.state = {};
	vi.clearAllMocks();
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

const currentEntry = {
	revision: 'current-root',
	current: true,
	available: true,
	created_at: '2024-01-15T10:35:00Z',
	ocr: {
		engine: 'automatic',
		languages: [],
		tessdata: null,
		paddle_model: null,
	},
} satisfies ExtractionHistoryEntry;
const newEntry = {
	revision: 'new-root',
	current: false,
	available: true,
	created_at: '2024-02-26T14:00:00Z',
	ocr: {
		engine: 'tesseract',
		languages: ['eng', 'deu'],
		tessdata: 'best',
		paddle_model: null,
	},
} satisfies ExtractionHistoryEntry;
const reextractLabel = 'Re-extract…';
const extractionsQuery = '?tab=extractions';
const revisionQuery = '?rev=new-root';

async function openReextract() {
	await userEvent.click(screen.getByRole('button', { name: reextractLabel }));
	return within(screen.getByRole('dialog', { name: 'Re-extract document' }));
}

function savedVersions() {
	return within(
		screen.getByRole('list', { name: 'Saved extractions' }),
	).getAllByRole('listitem');
}

describe('Read', () => {
	it('loads the main extraction and its header in a single read, with no extraction actions', async () => {
		const calls = serve();
		const { depends } = await openReader();
		expect(depends).toHaveBeenCalledWith('app:collection:col1');
		expect(calls).toHaveBeenCalledExactlyOnceWith('get_document_extraction', {
			...params,
			revision: null,
			ranges: [],
		});
		expect(screen.getByRole('heading', { name: 'notes.pdf' })).toBeVisible();
		expect(
			screen.getByText(`Added ${formatTimestamp(metadata.imported_at)}`),
		).toBeVisible();
		expect(screen.getByText('Reporter')).toBeVisible();
		expect(screen.getByText(/Main extraction/)).toHaveTextContent(
			formatTimestamp(currentEntry.created_at),
		);
		expect(screen.getByRole('link', { name: 'Read' })).toHaveAttribute(
			'aria-current',
			'page',
		);
		expect(screen.getByRole('link', { name: 'Extractions' })).toHaveAttribute(
			'href',
			readerPath + extractionsQuery,
		);
		expect(
			screen.queryByRole('button', { name: reextractLabel }),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Make main' }),
		).not.toBeInTheDocument();
		const article = within(
			screen.getByRole('article', { name: 'Document extraction' }),
		);
		expect(article.getByRole('heading', { name: 'Beginning' })).toBeVisible();
		expect(article.getByRole('heading', { name: 'End' })).toBeVisible();
		expect(article.getByText('canonical').tagName).toBe('STRONG');
		expect(
			screen.queryByText('Search covers only part of this document'),
		).not.toBeInTheDocument();
		expect(screen.getByText('A page has low contrast.')).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Back to documents' }),
		).toHaveAttribute('href', '/collections/col1/documents');

		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: null,
		});
	});

	it('returns through history to the filtered list after the collection refreshes', async () => {
		const listHref = '/collections/col1/documents?view=all&q=notes';
		page.state = { documentListHref: listHref };
		let name = metadata.name;
		serve({
			get_document_extraction: () =>
				extraction(undefined, { document: { ...metadata, name } }),
		});
		const reader = await openReader();
		const back = vi.spyOn(history, 'back').mockImplementation(() => {});

		name = 'updated-notes.pdf';
		await refreshCollection(params.collectionId);
		// With keepState Kit reruns the loads without dropping the list origin.
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
		await reader.rerender({ data: (await loadData()).data, params });
		expect(
			screen.getByRole('heading', { name: 'updated-notes.pdf' }),
		).toBeVisible();

		const link = screen.getByRole('link', { name: 'Back to documents' });
		expect(link).toHaveAttribute('href', listHref);
		await userEvent.click(link);
		expect(back).toHaveBeenCalledOnce();
	});

	it('keeps the original action available when Read has no extracted text', async () => {
		const calls = serve({ get_document_extraction: () => extraction('') });
		await openReader();
		expect(screen.getByText('No extractable text')).toBeVisible();
		expect(screen.queryByRole('article')).not.toBeInTheDocument();
		expect(screen.getByText('A page has low contrast.')).toBeVisible();
		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: null,
		});
	});

	it('reads named revisions in trash and can open their original, but offers no mutations', async () => {
		const calls = serve({
			get_document_extraction: () =>
				extraction('# Retained text', {
					document: trashed,
					revision: 'retained-root',
					created_at: '2024-01-15T10:33:00Z',
				}),
		});
		await openReader('?rev=retained-root');
		expect(calls).toHaveBeenCalledExactlyOnceWith('get_document_extraction', {
			...params,
			revision: 'retained-root',
			ranges: [],
		});
		expect(screen.getByText('In trash')).toBeVisible();
		expect(
			screen.getByRole('heading', { name: 'Retained text' }),
		).toBeVisible();
		expect(screen.getByRole('link', { name: 'Back to main' })).toHaveAttribute(
			'href',
			readerPath + '?rev=current-root',
		);
		expect(
			screen.queryByRole('button', { name: 'Make main' }),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: reextractLabel }),
		).not.toBeInTheDocument();

		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: 'retained-root',
		});
	});

	it.each(['', extractionsQuery])(
		'keeps the trash header but offers no original or extraction history without an active member (%s)',
		async (query) => {
			const calls = serve({
				get_document: () => trashed,
				get_document_extraction: () => {
					throw { code: 'document_not_found', message: 'Not an active member' };
				},
			});
			await openReader(query);
			expect(
				screen.getByRole('heading', { name: metadata.name }),
			).toBeVisible();
			expect(screen.getByText('In trash')).toBeVisible();
			expect(screen.getByText('This document is not available')).toBeVisible();
			expect(
				screen.queryByRole('link', { name: 'Extractions' }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole('button', { name: 'Open original' }),
			).not.toBeInTheDocument();
			expect(calls).not.toHaveBeenCalledWith('get_extraction_history', params);
		},
	);

	it.each(['?rev=one&rev=two', '?rev=', '?rev=%20name'])(
		'rejects an ambiguous or empty revision rather than opening main (%s)',
		async (url) => {
			const calls = serve();
			await openReader(url);
			expect(
				screen.getByRole('heading', { name: metadata.name }),
			).toBeVisible();
			expect(screen.getByText('Invalid extraction link')).toBeVisible();
			expect(calls).toHaveBeenCalledExactlyOnceWith('get_document', params);
			expect(
				screen.queryByRole('button', { name: 'Open original' }),
			).not.toBeInTheDocument();
		},
	);

	it.each([
		['artifact_not_found', 'This extraction is not retained'],
		['waiting_for_content', 'Waiting for content'],
		['not_extracted', 'This document has no readable extraction'],
	])(
		'shows %s distinctly, without falling back to main',
		async (code, message) => {
			const calls = serve({
				get_document_extraction: () => {
					throw { code, message: 'Read refused' };
				},
			});
			await openReader('?rev=exact');
			expect(screen.getByText(message)).toBeVisible();
			expect(screen.queryByRole('article')).not.toBeInTheDocument();
			expect(
				screen.queryByRole('button', { name: 'Make main' }),
			).not.toBeInTheDocument();
			expect(
				calls.mock.calls.filter(([cmd]) => cmd === 'get_document_extraction'),
			).toEqual([
				[
					'get_document_extraction',
					{ ...params, revision: 'exact', ranges: [] },
				],
			]);
		},
	);

	it.each([null, 'exact'])(
		'can open the original when extraction %s is still syncing',
		async (revision) => {
			const calls = serve({
				get_document_extraction: () => {
					throw {
						code: 'waiting_for_content',
						message: 'Extraction is still syncing',
					};
				},
			});
			await openReader(revision === null ? '' : `?rev=${revision}`);
			expect(
				screen.getByRole('heading', { name: metadata.name }),
			).toBeVisible();
			expect(screen.getByText('Waiting for content')).toBeVisible();
			await userEvent.click(
				screen.getByRole('button', { name: 'Open original' }),
			);
			expect(calls).toHaveBeenCalledWith('open_document_original', {
				...params,
				revision,
			});
		},
	);

	it.each([
		['document_not_found', 'This document is not available'],
		['waiting_for_content', 'Waiting for content'],
	])(
		'keeps the pinned %s error even if membership is missing',
		async (code, title) => {
			serve({
				get_document_extraction: () => {
					throw { code, message: 'Cannot read this revision yet' };
				},
				get_document: () => {
					throw { code: 'document_not_found', message: 'Not a member' };
				},
			});
			await openReader('?rev=exact');
			expect(screen.getByText(title)).toBeVisible();
			expect(screen.getByText('Cannot read this revision yet')).toBeVisible();
			expect(
				screen.queryByRole('button', { name: 'Open original' }),
			).not.toBeInTheDocument();
		},
	);

	it('propagates operational extraction errors without fetching metadata', async () => {
		const error = { code: 'io', message: 'Cannot read extraction' };
		const calls = serve({
			get_document_extraction: () => {
				throw error;
			},
		});
		await expect(loadData()).rejects.toEqual(error);
		expect(calls).toHaveBeenCalledExactlyOnceWith('get_document_extraction', {
			...params,
			revision: null,
			ranges: [],
		});
	});

	it('propagates operational metadata errors even when the extraction is waiting', async () => {
		const error = { code: 'io', message: 'Cannot read metadata' };
		serve({
			get_document_extraction: () => {
				throw {
					code: 'waiting_for_content',
					message: 'Extraction is still syncing',
				};
			},
			get_document: () => {
				throw error;
			},
		});
		await expect(loadData('?rev=exact')).rejects.toEqual(error);
	});
});

describe('Extractions', () => {
	it('lists versions in backend order and opens one without making it main or losing the list origin', async () => {
		const unavailable: ExtractionHistoryEntry = {
			revision: 'peer-root',
			current: false,
			available: false,
			created_at: null,
			ocr: null,
		};
		const calls = serve({
			get_extraction_history: () => [newEntry, currentEntry, unavailable],
			get_document_extraction: (payload) =>
				(payload as { revision: string | null }).revision === newEntry.revision
					? extraction('# Exact retained text', {
							revision: newEntry.revision,
							created_at: newEntry.created_at,
							diagnostics: {
								warnings: [
									{ source: 'pdf', message: 'This version used OCR.' },
								],
							},
						})
					: extraction(),
		});
		const listHref = '/collections/col1/documents?view=all&q=notes';
		page.state = {
			documentListHref: listHref,
		};
		const detail = await openReader();
		const filename = screen.getByRole('heading', { name: 'notes.pdf' });
		const original = screen.getByRole('button', { name: 'Open original' });
		const options = { replace: true, state: page.state };

		await userEvent.click(screen.getByRole('link', { name: 'Extractions' }));
		expect(goto).toHaveBeenCalledWith(readerPath + extractionsQuery, options);
		calls.mockClear();
		// An explicit Extractions tab takes precedence over a malformed Read link.
		await detail.rerender({
			data: (await loadData(extractionsQuery + '&rev=')).data,
			params,
		});
		expect(screen.getByRole('heading', { name: 'notes.pdf' })).toBe(filename);
		expect(screen.getByRole('button', { name: 'Open original' })).toBe(
			original,
		);
		expect(screen.getByRole('link', { name: 'Extractions' })).toHaveAttribute(
			'aria-current',
			'page',
		);
		expect(screen.getByRole('link', { name: 'Read' })).toHaveAttribute(
			'href',
			readerPath,
		);
		expect(screen.queryByRole('article')).not.toBeInTheDocument();
		expect(
			screen.queryByText('A page has low contrast.'),
		).not.toBeInTheDocument();
		expect(calls.mock.calls).toEqual(
			expect.arrayContaining([
				['get_document', params],
				['get_extraction_history', params],
			]),
		);
		expect(calls).not.toHaveBeenCalledWith(
			'get_document_extraction',
			expect.anything(),
		);
		await userEvent.click(original);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: null,
		});

		const [latest, main, peer] = savedVersions().map((row) => within(row));
		expect(
			latest.getByText(formatTimestamp(newEntry.created_at)),
		).toBeVisible();
		expect(
			latest.getByText(
				'Requested OCR: Tesseract only · Languages: English, German · Tesseract packs: Best',
			),
		).toBeVisible();
		expect(
			main.getByText(formatTimestamp(currentEntry.created_at)),
		).toBeVisible();
		expect(main.getByText('Main')).toBeVisible();
		expect(peer.getByText('Not available on this device')).toBeVisible();
		expect(peer.getByText('Requested OCR: Unavailable')).toBeVisible();
		expect(peer.getByRole('button', { name: 'Open' })).toBeDisabled();
		expect(
			screen.queryByRole('button', { name: 'Make main' }),
		).not.toBeInTheDocument();

		const open = latest.getByRole('link', { name: 'Open' });
		expect(open).toHaveAttribute('href', readerPath + revisionQuery);
		await userEvent.click(open);
		expect(goto).toHaveBeenCalledWith(readerPath + revisionQuery, options);
		await detail.rerender({
			data: (await loadData(revisionQuery)).data,
			params,
		});
		expect(screen.getByRole('link', { name: 'Read' })).toHaveAttribute(
			'aria-current',
			'page',
		);
		expect(
			screen.getByRole('heading', { name: 'Exact retained text' }),
		).toBeVisible();
		expect(screen.getByText(/Reading extraction from/)).toHaveTextContent(
			formatTimestamp(newEntry.created_at),
		);
		expect(screen.getByText('This version used OCR.')).toBeVisible();
		expect(
			screen.queryByText('A page has low contrast.'),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: reextractLabel }),
		).not.toBeInTheDocument();
		expect(calls).not.toHaveBeenCalledWith(
			'select_extraction',
			expect.anything(),
		);
		const mainLink = screen.getByRole('link', { name: 'Back to main' });
		expect(mainLink).toHaveAttribute('href', readerPath);
		await userEvent.click(mainLink);
		expect(goto).toHaveBeenCalledWith(readerPath, options);
		await detail.rerender({ data: (await loadData()).data, params });
		expect(screen.getByRole('heading', { name: 'Beginning' })).toBeVisible();

		const backLink = screen.getByRole('link', { name: 'Back to documents' });
		expect(backLink).toHaveAttribute('href', listHref);
		const back = vi.spyOn(history, 'back').mockImplementation(() => {});
		await userEvent.click(backLink);
		expect(back).toHaveBeenCalledOnce();
	});

	it('reports Open original failures without leaving the Extractions view', async () => {
		serve({
			open_document_original: () => {
				throw { code: 'io', message: 'Cannot open file' };
			},
		});
		await openReader(extractionsQuery);
		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to open original: Cannot open file',
		);
		expect(screen.getByRole('button', { name: 'Open original' })).toBeEnabled();
		expect(screen.getByRole('link', { name: 'Extractions' })).toHaveAttribute(
			'aria-current',
			'page',
		);
		expect(goto).not.toHaveBeenCalled();
	});

	it('keeps re-extraction available when the history read fails', async () => {
		serve({
			get_extraction_history: () => {
				throw { code: 'internal', message: 'History read failed' };
			},
		});
		await openReader(extractionsQuery);
		expect(screen.getByRole('alert')).toHaveTextContent(
			'Failed to load extraction history: History read failed',
		);
		expect(screen.getByRole('button', { name: reextractLabel })).toBeEnabled();
	});

	it('keeps saved extractions usable when OCR preferences cannot be read', async () => {
		serve({
			get_ocr_settings: () => {
				throw { code: 'io', message: 'Unreadable settings' };
			},
			get_extraction_history: () => [currentEntry, newEntry],
		});
		await openReader(extractionsQuery);
		expect(screen.getAllByRole('link', { name: 'Open' })).toHaveLength(2);
		expect(screen.getByRole('alert')).toHaveTextContent(
			'Couldn’t load OCR preferences: Unreadable settings',
		);
		expect(screen.getByRole('button', { name: reextractLabel })).toBeDisabled();
	});

	it('discards canceled edits and lets the user re-extract with the saved defaults unchanged', async () => {
		const calls = serve({ create_extraction: () => undefined });
		const { depends } = await openReader(extractionsQuery);
		expect(depends).toHaveBeenCalledWith('app:ocr');
		let dialog = await openReextract();
		await userEvent.selectOptions(
			dialog.getByLabelText('OCR engine'),
			'PaddleOCR only',
		);
		await userEvent.selectOptions(
			dialog.getByLabelText('PaddleOCR model'),
			'PP-OCRv6 Small',
		);
		await userEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(calls).not.toHaveBeenCalledWith(
			'create_extraction',
			expect.anything(),
		);

		dialog = await openReextract();
		expect(dialog.getByLabelText('OCR engine')).toHaveDisplayValue('Automatic');
		expect(
			dialog.getByLabelText('PaddleOCR fallback model'),
		).toHaveDisplayValue('Default');
		await userEvent.click(dialog.getByRole('button', { name: 'Re-extract' }));
		expect(calls).toHaveBeenCalledWith('create_extraction', {
			...params,
			preferences: ocrSettings.preferences,
		});
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	});

	it('re-extracts with the edited OCR preferences without changing defaults or selecting the result', async () => {
		const job = Promise.withResolvers<void>();
		let entries: ExtractionHistoryEntry[] = [currentEntry];
		const calls = serve({
			get_extraction_history: () => entries,
			create_extraction: () => job.promise,
		});
		const reader = await openReader(extractionsQuery);
		const dialog = await openReextract();
		expect(dialog.getByLabelText('OCR engine')).toHaveDisplayValue('Automatic');
		expect(
			dialog.getByLabelText('Tesseract language packs'),
		).toHaveDisplayValue('Fast');
		expect(
			dialog.getByRole('list', { name: 'Selected OCR languages' }),
		).toHaveTextContent('English');
		await userEvent.selectOptions(
			dialog.getByLabelText('OCR engine'),
			'Tesseract only',
		);
		await userEvent.selectOptions(
			dialog.getByLabelText('Add an OCR language'),
			'German',
		);
		await userEvent.selectOptions(
			dialog.getByLabelText('Tesseract language packs'),
			'Best',
		);
		await userEvent.click(dialog.getByRole('button', { name: 'Re-extract' }));
		expect(calls).toHaveBeenCalledWith('create_extraction', {
			...params,
			preferences: newEntry.ocr,
		});
		expect(calls).not.toHaveBeenCalledWith(
			'set_ocr_preferences',
			expect.anything(),
		);
		expect(
			dialog.getByRole('button', { name: 'Re-extracting…' }),
		).toBeDisabled();
		expect(dialog.getByLabelText('OCR engine')).toBeDisabled();
		await userEvent.click(dialog.getByRole('button', { name: 'Close' }));
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Re-extracting…' }),
		).toBeDisabled();
		expect(invalidate).not.toHaveBeenCalled();

		await reader.rerender({ data: (await loadData()).data, params });
		expect(screen.getByRole('article')).toBeVisible();
		await reader.rerender({
			data: (await loadData(extractionsQuery)).data,
			params,
		});
		expect(
			screen.getByRole('button', { name: 'Re-extracting…' }),
		).toBeDisabled();

		entries = [newEntry, currentEntry];
		job.resolve();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		await reader.rerender({
			data: (await loadData(extractionsQuery)).data,
			params,
		});
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(screen.getByRole('button', { name: reextractLabel })).toBeEnabled();
		const [latest, main] = savedVersions().map((row) => within(row));
		expect(latest.getByRole('link', { name: 'Open' })).toHaveAttribute(
			'href',
			readerPath + revisionQuery,
		);
		expect(latest.queryByText('Main')).not.toBeInTheDocument();
		expect(main.getByText('Main')).toBeVisible();
		expect(screen.getByRole('link', { name: 'Extractions' })).toHaveAttribute(
			'aria-current',
			'page',
		);
		expect(goto).not.toHaveBeenCalled();
		expect(calls).not.toHaveBeenCalledWith(
			'select_extraction',
			expect.anything(),
		);
	});

	it('does not let a previous reader’s pending action clear the next reader’s busy state or show its error', async () => {
		const first = Promise.withResolvers<void>();
		const next = Promise.withResolvers<void>();
		const other = { ...params, documentId: 'doc2' };
		serve({
			create_extraction: (payload) =>
				(payload as typeof params).documentId === params.documentId
					? first.promise
					: next.promise,
		});
		const reader = await openReader(extractionsQuery);
		const firstDialog = await openReextract();
		await userEvent.click(
			firstDialog.getByRole('button', { name: 'Re-extract' }),
		);
		await reader.rerender({
			data: (await loadData(extractionsQuery, other)).data,
			params: other,
		});
		const nextDialog = await openReextract();
		const engine = nextDialog.getByLabelText('OCR engine');
		await userEvent.selectOptions(engine, 'Tesseract only');
		await userEvent.click(
			nextDialog.getByRole('button', { name: 'Re-extract' }),
		);

		await act(async () => {
			first.reject({ code: 'internal', message: 'First extraction failed' });
			await first.promise.catch(() => {});
		});
		expect(
			screen.getByRole('button', { name: 'Re-extracting…' }),
		).toBeDisabled();
		expect(screen.queryByRole('alert')).not.toBeInTheDocument();

		next.reject({ code: 'internal', message: 'Second extraction failed' });
		expect(await nextDialog.findByRole('alert')).toHaveTextContent(
			'Failed to re-extract document: Second extraction failed',
		);
		expect(engine).toHaveDisplayValue('Tesseract only');
		expect(
			nextDialog.getByRole('button', { name: 'Re-extract' }),
		).toBeEnabled();
		expect(invalidate).not.toHaveBeenCalled();
	});
});

describe('Make main', () => {
	it('selects the exact open version and keeps its text in place while refreshing', async () => {
		const job = Promise.withResolvers<void>();
		let selected = currentEntry.revision;
		const calls = serve({
			get_document_extraction: () =>
				extraction('# Named extraction', {
					revision: newEntry.revision,
					current_revision: selected,
					created_at: newEntry.created_at,
				}),
			select_extraction: () => job.promise,
		});
		const reader = await openReader(revisionQuery);
		expect(calls).toHaveBeenCalledExactlyOnceWith('get_document_extraction', {
			...params,
			revision: newEntry.revision,
			ranges: [],
		});
		const heading = screen.getByRole('heading', { name: 'Named extraction' });
		expect(
			screen.getByText(
				'Making this version main changes what search and research use.',
			),
		).toBeVisible();
		await userEvent.click(screen.getByRole('button', { name: 'Make main' }));
		expect(calls).toHaveBeenCalledWith('select_extraction', {
			...params,
			revision: newEntry.revision,
		});
		expect(screen.getByRole('button', { name: 'Making main…' })).toBeDisabled();
		expect(screen.getByRole('link', { name: 'Back to main' })).toBeVisible();
		expect(invalidate).not.toHaveBeenCalled();

		selected = newEntry.revision;
		job.resolve();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true),
		);
		await reader.rerender({
			data: (await loadData(revisionQuery)).data,
			params,
		});
		expect(screen.getByRole('heading', { name: 'Named extraction' })).toBe(
			heading,
		);
		expect(screen.getByText(/Main extraction/)).toHaveTextContent(
			formatTimestamp(newEntry.created_at),
		);
		expect(
			screen.queryByRole('link', { name: 'Back to main' }),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('button', { name: 'Make main' }),
		).not.toBeInTheDocument();
		expect(goto).not.toHaveBeenCalled();
	});

	it('reports selection errors without navigating or replacing the text', async () => {
		serve({
			get_document_extraction: () =>
				extraction('# Named extraction', {
					revision: newEntry.revision,
					created_at: newEntry.created_at,
				}),
			select_extraction: () => {
				throw { code: 'io', message: 'Cannot save selection' };
			},
		});
		await openReader(revisionQuery);
		await userEvent.click(screen.getByRole('button', { name: 'Make main' }));
		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to make extraction main: Cannot save selection',
		);
		expect(
			screen.getByRole('heading', { name: 'Named extraction' }),
		).toBeVisible();
		expect(screen.getByRole('button', { name: 'Make main' })).toBeEnabled();
		expect(invalidate).not.toHaveBeenCalled();
		expect(goto).not.toHaveBeenCalled();
	});
});

function showInViewport() {
	const callbacks = new Map<Element, IntersectionObserverCallback>();
	vi.stubGlobal(
		'IntersectionObserver',
		class {
			constructor(private readonly callback: IntersectionObserverCallback) {}
			observe(node: Element) {
				callbacks.set(node, this.callback);
			}
			unobserve(node: Element) {
				callbacks.delete(node);
			}
			disconnect() {
				callbacks.clear();
			}
		},
	);
	return (node: Element) =>
		callbacks.get(node)?.(
			[{ target: node, isIntersecting: true } as IntersectionObserverEntry],
			{} as IntersectionObserver,
		);
}

describe('Canonical Markdown in Read', () => {
	it('renders nested lists, tables, links and code spans', async () => {
		const list = '> - [x] same\n>   - [same](https://example.test/same)\n\n';
		const table = '| same | same |\n| --- | --- |\n| a\\|b | **same** |\n\n';
		const code = '` same `, ` same `\n';
		serve({ get_document_extraction: () => extraction(list + table + code) });
		const { container } = await openReader();
		const link = screen.getByRole('link', { name: 'same' });
		expect(link).toHaveAttribute('href', 'https://example.test/same');
		expect(link.closest('li')?.parentElement?.closest('li')).toHaveTextContent(
			'same',
		);
		expect(screen.getAllByRole('columnheader')).toHaveLength(2);
		expect(screen.getByRole('cell', { name: 'a|b' })).toBeVisible();
		expect(container.querySelectorAll('code')).toHaveLength(2);
	});

	it('preserves lazy nested quotes, entities and astral characters', async () => {
		const markdown =
			'> > same\nsame\n> > same\n\n🪶 &amp; 🪶 &#x1F9EA; <span>safe</span>';
		serve({ get_document_extraction: () => extraction(markdown) });
		await openReader();
		const article = screen.getByRole('article');
		expect(article.querySelector('blockquote blockquote')).toHaveTextContent(
			'same same same',
		);
		expect(article).toHaveTextContent('🪶 & 🪶 🧪 <span>safe</span>');
	});

	it('escapes raw tags, disables unsafe link schemes and loads only exact retained raster figures', async () => {
		const markdown = [
			'<iframe src="https://remote.test"></iframe><img src="https://remote.test/raw.png">',
			'<!-- <script>bad()</script> -->',
			'[unsafe](javascript:bad()) [safe](https://example.test/)',
			'![retained](image_0.jpeg) ![repeat](image_0.jpeg) ![wrong suffix](image_0.png)',
			'![svg](image_1.svg) ![html](image_2.png) ![unknown](image_9.jpeg)',
			'![remote](https://remote.test/image_0.jpeg) ![peer](//peer.test/image_0.jpeg) ![relative](other/image_0.jpeg) ![inline](data:image/png;base64,abc)',
		].join('\n\n');
		const calls = serve({
			get_document_extraction: () =>
				extraction(markdown, {
					revision: 'retained-root',
					figures: [
						{ occurrence: 0, mime: 'image/jpeg' },
						{ occurrence: 1, mime: 'image/svg+xml' },
						{ occurrence: 2, mime: 'text/html' },
					],
				}),
			get_document_figure: () => new Uint8Array([0xff, 0xd8]).buffer,
		});
		const show = showInViewport();
		const create = vi.fn(() => 'blob:retained-figure');
		const revoke = vi.fn();
		vi.stubGlobal(
			'URL',
			class extends URL {
				static createObjectURL = create;
				static revokeObjectURL = revoke;
			},
		);
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
		const { container, unmount } = await openReader(
			'?rev=retained-root&start=0&end=7#figure-0',
		);
		expect(
			container.querySelector('iframe, script, [src]'),
		).not.toBeInTheDocument();
		expect(
			screen.queryByRole('link', { name: 'unsafe' }),
		).not.toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'safe' })).toHaveAttribute(
			'href',
			'https://example.test/',
		);
		const first = screen.getByRole('img', { name: 'retained' });
		const repeat = screen.getByRole('img', { name: 'repeat' });
		expect(screen.getAllByRole('img')).toEqual([first, repeat]);
		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: 'retained-root',
			ranges: [],
		});
		expect(container.querySelector('mark')).not.toBeInTheDocument();
		expect(scroll).not.toHaveBeenCalled();
		expect(calls).not.toHaveBeenCalledWith(
			'get_document_figure',
			expect.anything(),
		);

		show(first);
		show(repeat);
		await waitFor(() =>
			expect(repeat).toHaveAttribute('src', 'blob:retained-figure'),
		);
		expect(first).toHaveAttribute('src', 'blob:retained-figure');
		expect(
			calls.mock.calls.filter(([cmd]) => cmd === 'get_document_figure'),
		).toEqual([
			[
				'get_document_figure',
				{ ...params, revision: 'retained-root', occurrence: 0 },
			],
		]);
		expect(create).toHaveBeenCalledWith(
			expect.objectContaining({ type: 'image/jpeg', size: 2 }),
		);
		unmount();
		expect(revoke).toHaveBeenCalledWith('blob:retained-figure');
	});
});
