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
import Chat from '#lib/components/Chat.svelte';
import { formatTimestamp } from '#lib/format.js';
import * as chat from '#lib/stores/conversations.svelte.js';
import type { TranscriptItem } from '#lib/types/chat.js';
import type {
	DocumentExtraction,
	DocumentSummary,
	ExtractionHistoryEntry,
	SourceRange,
} from '#lib/types/documents.js';
import type { OcrSettings } from '#lib/types/ocr.js';
import { load } from './+page';
import DocumentPage from './+page.svelte';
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
const summary: DocumentSummary = {
	id: params.documentId,
	name: 'notes.pdf',
	membership: { state: 'active' },
	imported_by: 'Reporter',
	imported_at: '2024-01-15T10:30:00Z',
	status: { status: 'ready', mime: 'application/pdf' },
	partially_indexed: true,
};
const trashed: DocumentSummary = {
	...summary,
	membership: { state: 'trashed', by: 'Reporter', at: '2024-03-10T01:00:00Z' },
};

function extraction(
	markdown = '# Beginning\n\nFull **canonical** text.\n\n## End',
	overrides: Partial<DocumentExtraction> = {},
): DocumentExtraction {
	return {
		document_id: params.documentId,
		name: 'notes.pdf',
		revision: 'current-root',
		current_revision: 'current-root',
		mime: 'application/pdf',
		markdown,
		figures: [],
		diagnostics: {
			warnings: [{ source: 'pdf', message: 'A page has low contrast.' }],
		},
		partially_indexed: true,
		...overrides,
	};
}

function serve(overrides: Record<string, (payload: unknown) => unknown> = {}) {
	const call = vi.fn((command: string, payload: unknown) => {
		if (Object.hasOwn(overrides, command)) return overrides[command](payload);
		switch (command) {
			case 'get_document':
				return summary;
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

/** A fixture's ranges are authored from exact Markdown prefixes, in bytes. */
function range(prefix: string, cited: string): SourceRange {
	const encoder = new TextEncoder();
	return {
		start_byte: encoder.encode(prefix).length,
		end_byte: encoder.encode(prefix + cited).length,
	};
}

function query(revision: string, ...ranges: SourceRange[]) {
	const params = new URLSearchParams({ rev: revision });
	for (const { start_byte, end_byte } of ranges) {
		params.append('start', String(start_byte));
		params.append('end', String(end_byte));
	}
	return `?${params}`;
}

beforeEach(() => {
	page.state = {};
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

describe('Document reader', () => {
	it('opens a linked quote from a reopened answer and highlights every stored occurrence in trash', async () => {
		const quote = 'Café ☕';
		const prefix = '# Début\n\nBefore ';
		const markdown = `${prefix}${quote} and ${quote} after.\n\n## Fin`;
		const ranges = [
			range(prefix, quote),
			range(`${prefix}${quote} and `, quote),
		];
		const transcript: TranscriptItem[] = [
			{
				key: '1-0',
				kind: 'assistant_text',
				name: '',
				text: 'The label appears twice: [[insight-citation:0]].',
				provisional: false,
				streaming: false,
				is_error: false,
				evidence: [],
				answer_citations: [
					{
						quote,
						verified: true,
						ranges,
						citation: {
							collection_id: 'col1',
							document_id: 'doc1',
							document_name: 'notes.pdf',
							revision: 'retained-root',
							start_byte: 0,
							end_byte: new TextEncoder().encode(markdown).length,
						},
					},
				],
			},
		];
		const researchPath = '/collections/col1/research';
		page.url = new URL(researchPath, 'http://localhost');
		mockIPC((command) => {
			if (command !== 'load_conversation')
				throw new Error(`Unexpected command ${command}`);
			return {
				id: 'existing',
				collection_id: 'col1',
				title: 'Reopened',
				transcript,
			};
		});
		await chat.initialize('col1', [{ id: 'existing', title: 'Reopened' }]);
		const { unmount } = render(Chat, {
			props: {
				collection: { id: 'col1', name: 'Research', document_count: 1 },
				providerReady: true,
			},
		});
		const link = screen.getByRole('link', { name: `“${quote}”` });
		const href = link.getAttribute('href')!;
		expect(link.closest('p')).toHaveTextContent(
			`The label appears twice: “${quote}”.`,
		);
		await userEvent.click(link);
		const origin = {
			label: 'Back to conversation' as const,
			href: researchPath,
		};
		expect(goto).toHaveBeenCalledWith(href, {
			state: { sourceOrigin: origin },
		});
		unmount();
		page.state = { sourceOrigin: origin };

		const calls = serve({
			get_document: () => trashed,
			get_document_extraction: () =>
				extraction(markdown, { revision: 'retained-root' }),
		});
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
		await openReader(new URL(href, 'http://localhost').search);
		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: 'retained-root',
			ranges,
		});
		const article = screen.getByRole('article');
		const highlights = article.querySelectorAll('mark');
		expect(Array.from(highlights, (mark) => mark.textContent)).toEqual([
			quote,
			quote,
		]);
		expect(scroll.mock.instances[0]).toBe(highlights[0]);
		expect(within(article).getByRole('heading', { name: 'Fin' })).toBeVisible();
		expect(screen.getByText('In trash')).toBeVisible();
		expect(screen.getByRole('link', { name: 'View current' })).toHaveAttribute(
			'href',
			`${readerPath}?rev=current-root`,
		);
		const back = vi.spyOn(history, 'back').mockImplementation(() => {});
		await userEvent.click(
			screen.getByRole('link', { name: 'Back to conversation' }),
		);
		expect(back).toHaveBeenCalledOnce();
		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: 'retained-root',
		});
	});

	it('opens the current extraction at the top and keeps the normal document actions', async () => {
		const calls = serve();
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
		const { depends } = await openReader();

		expect(depends).toHaveBeenCalledWith('app:collection:col1');
		expect(calls).toHaveBeenCalledWith('get_document', params);
		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: null,
			ranges: [],
		});
		expect(screen.getByRole('heading', { name: 'notes.pdf' })).toBeVisible();
		const article = within(
			screen.getByRole('article', { name: 'Document extraction' }),
		);
		expect(article.getByRole('heading', { name: 'Beginning' })).toBeVisible();
		expect(article.getByRole('heading', { name: 'End' })).toBeVisible();
		expect(article.getByText('canonical').tagName).toBe('STRONG');
		expect(
			screen.getByText('Search covers only part of this document'),
		).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Back to documents' }),
		).toHaveAttribute('href', '/collections/col1/documents');
		expect(screen.queryByText('Cited extraction')).not.toBeInTheDocument();
		expect(scroll).not.toHaveBeenCalled();

		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: null,
		});
	});

	it('opens exact retained Markdown in trash and scrolls to the first URL range, not the earliest or first matching text', async () => {
		const beginning = '# Intro 🛰️\r\n\r\n**déjà** then **déjà**\r\n\r\n';
		const later = '> A **déjà** here, too.\r\n';
		const first = range(beginning + '> A **d', 'éjà');
		const second = range('# Intro 🛰️\r\n\r\n**déjà** then ', '**déjà**');
		const calls = serve({
			get_document: () => trashed,
			get_document_extraction: () =>
				extraction(beginning + later, { revision: 'retained-root' }),
		});
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
		const { container } = await openReader(
			query('retained-root', first, second),
		);

		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: 'retained-root',
			ranges: [first, second],
		});
		expect(screen.getByText('In trash')).toBeVisible();
		expect(screen.getByText('Cited extraction')).toBeVisible();
		const marks = [...container.querySelectorAll('mark')];
		expect(marks.map((mark) => mark.textContent)).toEqual(['déjà', 'éjà']);
		expect(marks[0].closest('p')).toHaveTextContent('déjà then déjà');
		expect(marks[1].closest('blockquote')).toHaveTextContent(
			'A déjà here, too.',
		);
		expect(scroll.mock.instances).toEqual([marks[1]]);

		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);
		expect(calls).toHaveBeenCalledWith('open_document_original', {
			...params,
			revision: 'retained-root',
		});

		const current = screen.getByRole('link', { name: 'View current' });
		expect(current).toHaveAttribute('href', `${readerPath}?rev=current-root`);
		await userEvent.click(current);
		expect(goto).toHaveBeenCalledWith(`${readerPath}?rev=current-root`, {
			replace: true,
			state: page.state,
		});
	});

	it('re-opens the named current extraction without ranges in trash', async () => {
		const calls = serve({ get_document: () => trashed });
		await openReader(query('current-root'));
		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: 'current-root',
			ranges: [],
		});
		expect(screen.getByText('In trash')).toBeVisible();
		expect(screen.getByRole('article')).toBeVisible();
		expect(screen.queryByText('Cited extraction')).not.toBeInTheDocument();
		expect(calls).not.toHaveBeenCalledWith('get_extraction_history', params);
		expect(calls).not.toHaveBeenCalledWith('get_ocr_settings', {});
		expect(
			screen.queryByRole('button', { name: reextractLabel }),
		).not.toBeInTheDocument();
	});

	it.each([
		'?start=1&end=3',
		'?rev=old&start=1',
		'?rev=old&end=3&start=1',
		'?rev=old&start=1&start=3&end=4&end=7',
		'?rev=old&start=0&end=0',
		'?rev=one&rev=two',
		'?rev=x&start=0&end=9007199254740992',
		'?find=note',
	])(
		'reports malformed reader links without reading different evidence (%s)',
		async (url) => {
			const calls = serve();
			await openReader(url);
			expect(screen.getByText('Invalid source link')).toBeVisible();
			expect(calls).not.toHaveBeenCalledWith('get_extraction_history', params);
			expect(calls).not.toHaveBeenCalledWith(
				'get_document_extraction',
				expect.anything(),
			);
		},
	);

	it.each([
		['artifact_not_found', 'This extraction is not retained'],
		['invalid_range', 'This citation is not a valid range of the extraction'],
		['waiting_for_content', 'Waiting for content'],
		['not_extracted', 'This document has no readable extraction'],
	])(
		'shows %s distinctly, without falling back to current',
		async (code, message) => {
			const calls = serve({
				get_document_extraction: () => {
					throw { code, message: 'Read refused' };
				},
			});
			await openReader('?rev=exact&start=1&end=2');
			expect(screen.getByText(message)).toBeVisible();
			expect(screen.queryByRole('article')).not.toBeInTheDocument();
			if (code === 'invalid_range') {
				expect(calls).not.toHaveBeenCalledWith(
					'get_extraction_history',
					params,
				);
			}
			expect(calls).not.toHaveBeenCalledWith(
				'get_document_extraction',
				expect.objectContaining({ revision: null }),
			);
		},
	);

	it('distinguishes a missing member from an extraction that has not synced', async () => {
		serve({
			get_document: () => {
				throw { code: 'document_not_found', message: 'Not a member' };
			},
		});
		await openReader('?rev=exact');
		expect(screen.getByText('This document is not available')).toBeVisible();
	});
});

const currentEntry: ExtractionHistoryEntry = {
	revision: 'current-root',
	current: true,
	available: true,
	created_at: '2024-01-15T10:30:00Z',
	ocr: {
		engine: 'automatic',
		languages: [],
		tessdata: null,
		paddle_model: null,
	},
};
const newEntry: ExtractionHistoryEntry = {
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
};
const reextractLabel = 'Re-extract…';
const selectLabel = 'Use for search and research';

async function openReextract() {
	await userEvent.click(screen.getByRole('button', { name: reextractLabel }));
	return within(screen.getByRole('dialog', { name: 'Re-extract document' }));
}

function historyEntry(revision: string) {
	return within(screen.getByText(revision).closest('li')!);
}

async function showHistory() {
	await userEvent.click(screen.getByText('Extraction history'));
}

describe('Extraction history', () => {
	it('shows backend-ordered history and opens an exact revision without selecting it', async () => {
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
					? extraction('# Exact retained text', { revision: newEntry.revision })
					: extraction(),
		});
		const reader = await openReader();
		expect(calls).toHaveBeenCalledWith('get_extraction_history', params);
		await showHistory();

		const rows = within(
			screen.getByRole('list', { name: 'Extraction revisions' }),
		).getAllByRole('listitem');
		expect(rows).toHaveLength(3);
		expect(rows[0]).toHaveTextContent(newEntry.revision);
		expect(rows[1]).toHaveTextContent(currentEntry.revision);
		expect(rows[2]).toHaveTextContent(unavailable.revision);
		const newest = historyEntry(newEntry.revision);
		expect(
			newest.getByText(formatTimestamp(newEntry.created_at!)),
		).toBeVisible();
		expect(
			newest.getByText(
				'Requested OCR: Tesseract only · Languages: English, German · Tesseract packs: Best',
			),
		).toBeVisible();
		expect(
			historyEntry(currentEntry.revision).getByText('Current'),
		).toBeVisible();
		expect(
			historyEntry(currentEntry.revision).getByRole('button', {
				name: selectLabel,
			}),
		).toBeDisabled();
		const peer = historyEntry(unavailable.revision);
		expect(peer.getByText('Not available on this device')).toBeVisible();
		expect(peer.getByText('Requested OCR: Unavailable')).toBeVisible();
		expect(
			peer.getByRole('button', { name: 'Open extraction' }),
		).toBeDisabled();
		expect(peer.getByRole('button', { name: selectLabel })).toBeDisabled();

		const href = newest
			.getByRole('link', { name: 'Open extraction' })
			.getAttribute('href')!;
		expect(href).toBe(`${readerPath}?rev=new-root`);
		reader.unmount();
		await openReader(new URL(href, 'http://localhost').search);
		expect(calls).toHaveBeenCalledWith('get_document_extraction', {
			...params,
			revision: newEntry.revision,
			ranges: [],
		});
		expect(
			screen.getByRole('heading', { name: 'Exact retained text' }),
		).toBeVisible();
		expect(screen.getByText('Noncurrent extraction')).toBeVisible();
		expect(screen.queryByText('Cited extraction')).not.toBeInTheDocument();
		expect(screen.getByRole('link', { name: 'View current' })).toHaveAttribute(
			'href',
			`${readerPath}?rev=current-root`,
		);
		expect(calls).not.toHaveBeenCalledWith(
			'select_extraction',
			expect.anything(),
		);
	});

	it('keeps the extraction readable and re-extraction available when the history read fails', async () => {
		serve({
			get_extraction_history: () => {
				throw { code: 'internal', message: 'History read failed' };
			},
		});
		await openReader();
		expect(screen.getByRole('alert')).toHaveTextContent(
			'Failed to load extraction history: History read failed',
		);
		expect(screen.getByRole('article')).toBeVisible();
		expect(screen.getByRole('button', { name: reextractLabel })).toBeEnabled();
	});

	it('keeps the extraction and history usable when OCR preferences cannot be read', async () => {
		serve({
			get_ocr_settings: () => {
				throw { code: 'io', message: 'Unreadable settings' };
			},
			get_extraction_history: () => [currentEntry, newEntry],
		});
		await openReader();
		await showHistory();
		expect(screen.getByRole('article')).toBeVisible();
		expect(
			historyEntry(newEntry.revision).getByRole('button', {
				name: selectLabel,
			}),
		).toBeEnabled();
		expect(screen.getByRole('alert')).toHaveTextContent(
			'Couldn’t load OCR preferences: Unreadable settings',
		);
		expect(screen.getByRole('button', { name: reextractLabel })).toBeDisabled();
	});

	it('discards canceled edits and lets the user re-extract with the saved defaults unchanged', async () => {
		const calls = serve({ create_extraction: () => undefined });
		const { depends } = await openReader();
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
		let entries: ExtractionHistoryEntry[] = [];
		const calls = serve({
			get_document_extraction: () => {
				throw { code: 'not_extracted', message: 'No current extraction' };
			},
			get_extraction_history: () => entries,
			create_extraction: () => job.promise,
		});
		const reader = await openReader();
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

		entries = [newEntry];
		job.resolve();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		await reader.rerender({ data: (await loadData()).data, params });
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(screen.getByRole('button', { name: reextractLabel })).toBeEnabled();
		expect(
			historyEntry(newEntry.revision).getByRole('button', {
				name: selectLabel,
			}),
		).toBeEnabled();
		expect(screen.getByText('No current extraction')).toBeVisible();
		expect(calls).not.toHaveBeenCalledWith(
			'select_extraction',
			expect.anything(),
		);
	});

	it('selects only the requested revision and waits for the backend before refreshing', async () => {
		const job = Promise.withResolvers<void>();
		let selected = currentEntry.revision;
		const calls = serve({
			get_document_extraction: () =>
				extraction('# Named extraction', {
					revision: newEntry.revision,
					current_revision: selected,
				}),
			get_extraction_history: () =>
				[newEntry, currentEntry].map((entry) => ({
					...entry,
					current: entry.revision === selected,
				})),
			select_extraction: () => job.promise,
		});
		const reader = await openReader(query(newEntry.revision));
		await showHistory();
		await userEvent.click(
			historyEntry(newEntry.revision).getByRole('button', {
				name: selectLabel,
			}),
		);
		expect(calls).toHaveBeenCalledWith('select_extraction', {
			...params,
			revision: newEntry.revision,
		});
		expect(
			historyEntry(newEntry.revision).getByRole('button', {
				name: 'Selecting…',
			}),
		).toBeDisabled();
		expect(
			historyEntry(currentEntry.revision).getByText('Current'),
		).toBeVisible();
		expect(screen.getByRole('button', { name: reextractLabel })).toBeDisabled();
		expect(invalidate).not.toHaveBeenCalled();

		selected = newEntry.revision;
		job.resolve();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collection:col1'),
		);
		await reader.rerender({
			data: (await loadData(query(newEntry.revision))).data,
			params,
		});
		expect(historyEntry(newEntry.revision).getByText('Current')).toBeVisible();
		expect(
			historyEntry(currentEntry.revision).getByRole('button', {
				name: selectLabel,
			}),
		).toBeEnabled();
		expect(screen.queryByText('Noncurrent extraction')).not.toBeInTheDocument();
		expect(goto).not.toHaveBeenCalled();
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
		const reader = await openReader();
		const firstDialog = await openReextract();
		await userEvent.click(
			firstDialog.getByRole('button', { name: 'Re-extract' }),
		);
		await reader.rerender({
			data: (await loadData('', other)).data,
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

describe('Canonical Markdown render', () => {
	it('maps repeated words through nested lists, tables, links and code spans', async () => {
		const list = '> - [x] same\n>   - [same](https://example.test/same)\n\n';
		const table = '| same | same |\n| --- | --- |\n| a\\|b | **same** |\n\n';
		const code = '` same `, ` same `\n';
		const markdown = list + table + code;
		const selections = [
			range('> - [x] same\n>   - [s', 'ame'),
			range(list + '| same | ', 'same'),
			range(list + '| same | same |\n| --- | --- |\n| a', '\\|b'),
			range(list + table + '` same `, ` s', 'ame'),
		];
		serve({ get_document_extraction: () => extraction(markdown) });
		const { container } = await openReader(
			query('current-root', ...selections),
		);
		const marks = [...container.querySelectorAll('mark')];
		expect(marks.map((mark) => mark.textContent)).toEqual([
			'ame',
			'same',
			'|b',
			'ame',
		]);
		expect(marks[0].closest('a')).toHaveAttribute(
			'href',
			'https://example.test/same',
		);
		expect(marks[1].closest('th')).toBe(screen.getAllByRole('columnheader')[1]);
		expect(marks[2].closest('td')).toHaveTextContent('a|b');
		expect(marks[3].closest('code')).toBe(
			container.querySelectorAll('code')[1],
		);
	});

	it('projects lazy nested quotes, entities and an astral scalar without changing their text', async () => {
		const prefix = '> > same\nsame\n> > same\n\n';
		const markdown = prefix + '🪶 &amp; 🪶 &#x1F9EA; <span>safe</span>';
		serve({ get_document_extraction: () => extraction(markdown) });
		const { container } = await openReader(
			query(
				'current-root',
				range('> > same\nsame\n> > s', 'ame'),
				range(prefix + '🪶 &', 'amp'),
				range(prefix + '🪶 &amp; ', '🪶'),
				range(prefix + '🪶 &amp; 🪶 ', '&#x1F9EA;'),
			),
		);
		const marks = [...container.querySelectorAll('mark')];
		expect(marks.map((mark) => mark.textContent)).toEqual([
			'ame',
			'&',
			'🪶',
			'🧪',
		]);
		expect(marks[0].closest('blockquote')?.parentElement?.tagName).toBe(
			'BLOCKQUOTE',
		);
		expect(screen.getByRole('article')).toHaveTextContent(
			'🪶 & 🪶 🧪 <span>safe</span>',
		);
	});

	it('scrolls to the source block for a destination-only citation without highlighting a repeated label', async () => {
		const prefix = 'same as elsewhere\n\n[same](';
		const destination = 'https://example.test/same';
		serve({
			get_document_extraction: () => extraction(prefix + destination + ')'),
		});
		const scroll = vi.spyOn(Element.prototype, 'scrollIntoView');
		const { container } = await openReader(
			query('current-root', range(prefix, destination)),
		);
		expect(container.querySelector('mark')).not.toBeInTheDocument();
		expect(scroll.mock.instances).toHaveLength(1);
		expect(
			(scroll.mock.instances[0] as Element).nextElementSibling,
		).toContainElement(screen.getByRole('link', { name: 'same' }));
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
			get_document: () => trashed,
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
			`${query('retained-root')}#figure-0`,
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
		expect(scroll.mock.instances).toEqual([first]);
		expect(screen.getByText('Cited extraction')).toBeVisible();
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
