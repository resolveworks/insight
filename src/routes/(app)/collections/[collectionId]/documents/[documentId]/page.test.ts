import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
	render,
	cleanup,
	screen,
	fireEvent,
	waitFor,
} from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import { page } from '$app/state';
import { goto } from '$app/navigation';
import { load } from './+page';
import DocumentPage from './+page.svelte';
import type { PageProps } from './$types';
import { FIND_DEBOUNCE_MS } from '#lib/components/document-reader.js';
import { CONTEXT_BYTES, FIND_LIMIT, WINDOW_BYTES } from './reader-request.js';
import type { Citation } from '#lib/types/chat.js';
import type {
	DocumentOutline,
	DocumentSummary,
	Passage,
} from '#lib/types/documents.js';

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async () => () => {}),
}));

const params = { collectionId: 'col1', documentId: 'doc1' };

// =============================================================================
// Backend fixtures
// =============================================================================

function activeSummary(
	overrides: Partial<DocumentSummary> = {},
): DocumentSummary {
	return {
		id: 'doc1',
		name: 'field-notes.pdf',
		membership: { state: 'active' },
		imported_by: 'journalist-a',
		imported_at: '2024-01-15T10:30:00Z',
		status: {
			status: 'ready',
			mime: 'application/pdf',
			units: { kind: 'page', total: 4 },
		},
		partially_indexed: false,
		...overrides,
	};
}

function outline(overrides: Partial<DocumentOutline> = {}): DocumentOutline {
	return {
		document_id: 'doc1',
		name: 'field-notes.pdf',
		revision: 'rev-1',
		mime: 'application/pdf',
		units: { kind: 'page', total: 4 },
		locations: [
			{ number: 1, start: 0, end: 60, sheet: null },
			{ number: 2, start: 60, end: 120, sheet: null },
		],
		figures: [],
		diagnostics: { method: 'native' },
		text_bytes: 120,
		partially_indexed: false,
		...overrides,
	};
}

function citation(overrides: Partial<Citation> = {}): Citation {
	return {
		collection_id: 'col1',
		document_id: 'doc1',
		document_name: 'field-notes.pdf',
		revision: 'rev-1',
		start_byte: 0,
		end_byte: 120,
		...overrides,
	};
}

function windowPassage(overrides: Partial<Passage> = {}): Passage {
	return {
		citation: citation(),
		segments: [{ text: 'Field notes from the estuary.', highlight: false }],
		unit_kind: 'page',
		labels: [{ number: 1 }],
		total_bytes: 120,
		has_more_before: false,
		has_more_after: false,
		figures: [],
		...overrides,
	};
}

function citedPassage(overrides: Partial<Passage> = {}): Passage {
	return {
		citation: citation({ start_byte: 20, end_byte: 40 }),
		segments: [
			{ text: 'the tide ', highlight: false },
			{ text: '„kam zweimal“', highlight: true },
			{ text: ' at dusk', highlight: false },
		],
		unit_kind: 'page',
		labels: [{ number: 2 }],
		total_bytes: 120,
		has_more_before: true,
		has_more_after: true,
		figures: [],
		...overrides,
	};
}

function foundPassage(startByte: number, quote: string): Passage {
	return {
		citation: citation({
			start_byte: startByte,
			end_byte: startByte + quote.length,
		}),
		segments: [
			{ text: '…', highlight: false },
			{ text: quote, highlight: true },
			{ text: '…', highlight: false },
		],
		unit_kind: 'page',
		labels: [{ number: 3 }],
		total_bytes: 400_000,
		has_more_before: true,
		has_more_after: true,
		figures: [],
	};
}

// =============================================================================
// Harness
// =============================================================================

type Handler = unknown | ((payload: never) => unknown);

/**
 * Answer the page's IPC calls, and record every argument it sent. A command a
 * test did not describe is a failure, not a silent `undefined`.
 */
function serve(overrides: Record<string, Handler> = {}) {
	const calls: Record<string, unknown[]> = {};
	const handlers: Record<string, Handler> = {
		get_document: activeSummary(),
		get_document_outline: outline(),
		read_document: () => windowPassage(),
		resolve_citation: () => citedPassage(),
		find_in_document: () => [],
		...overrides,
	};

	mockIPC((cmd, payload) => {
		(calls[cmd] ??= []).push(payload);
		if (!(cmd in handlers)) {
			throw { code: 'internal_error', message: `unexpected command ${cmd}` };
		}
		const handler = handlers[cmd];
		return typeof handler === 'function'
			? (handler as (payload: unknown) => unknown)(payload)
			: handler;
	});

	return calls;
}

function readerUrl(query = ''): URL {
	return new URL(`http://localhost/collections/col1/documents/doc1${query}`);
}

async function loadData(query = '') {
	const url = readerUrl(query);
	page.url = url;
	const depends = vi.fn();
	const data = (await load({
		params,
		depends,
		url,
	} as unknown as Parameters<typeof load>[0])) as PageProps['data'];
	return { data, depends };
}

async function openReader(query = '') {
	const { data, depends } = await loadData(query);
	const result = render(DocumentPage, { props: { data, params } });
	return { data, depends, ...result };
}

beforeEach(() => {
	page.url = readerUrl();
});

afterEach(() => {
	cleanup();
	vi.useRealTimers();
	vi.restoreAllMocks();
});

// =============================================================================
// The load
// =============================================================================

describe('Document reader load', () => {
	it('registers the collection dependency and reads summary, outline and window', async () => {
		const calls = serve();

		const { data, depends } = await loadData();

		expect(depends).toHaveBeenCalledWith('app:collection:col1');
		expect(calls.get_document).toEqual([
			{ collectionId: 'col1', documentId: 'doc1' },
		]);
		expect(calls.get_document_outline).toEqual([
			{ collectionId: 'col1', documentId: 'doc1' },
		]);
		expect(calls.read_document).toEqual([
			{
				collectionId: 'col1',
				documentId: 'doc1',
				// The window is read from the evidence the outline described.
				revision: 'rev-1',
				startByte: 0,
				maxBytes: WINDOW_BYTES,
			},
		]);
		expect(data.summary.name).toBe('field-notes.pdf');
		expect(data.outline?.revision).toBe('rev-1');
		expect(data.passage?.segments).toEqual(windowPassage().segments);
	});

	it('forwards a citation’s revision and exact bytes, never a derived index', async () => {
		const calls = serve();

		const { data } = await loadData('?rev=rev-1&start=1000&end=1004');

		expect(calls.resolve_citation).toEqual([
			{
				collectionId: 'col1',
				citation: {
					collection_id: 'col1',
					document_id: 'doc1',
					document_name: 'field-notes.pdf',
					revision: 'rev-1',
					start_byte: 1000,
					end_byte: 1004,
				},
				contextBytes: CONTEXT_BYTES,
			},
		]);
		expect(calls.read_document).toBeUndefined();
		expect(data.request).toEqual({
			kind: 'citation',
			revision: 'rev-1',
			startByte: 1000,
			endByte: 1004,
		});
	});

	it('finds literally over the whole document with bounded results', async () => {
		const calls = serve({
			find_in_document: () => [foundPassage(399_000, 'the last line')],
		});

		const { data } = await loadData('?find=the%20last%20line');

		expect(calls.find_in_document).toEqual([
			{
				collectionId: 'col1',
				documentId: 'doc1',
				query: 'the last line',
				limit: FIND_LIMIT,
				contextBytes: CONTEXT_BYTES,
			},
		]);
		expect(calls.read_document).toBeUndefined();
		expect(data.matches).toHaveLength(1);
	});

	it('reads a window from the byte the URL names, at the outline’s revision', async () => {
		const calls = serve();

		await loadData('?start=40000');

		expect(calls.read_document).toEqual([
			{
				collectionId: 'col1',
				documentId: 'doc1',
				revision: 'rev-1',
				startByte: 40000,
				maxBytes: WINDOW_BYTES,
			},
		]);
	});

	it('reads the window against the revision the outline reported', async () => {
		const calls = serve({
			get_document_outline: outline({ revision: 'rev-2' }),
		});

		const { data } = await loadData('?start=40000');

		expect(calls.read_document[0]).toMatchObject({ revision: 'rev-2' });
		expect(data.outline?.revision).toBe('rev-2');
	});

	it('reports a window that changed under it instead of mixing evidence', async () => {
		serve({
			read_document: () => {
				throw {
					code: 'stale_revision',
					message: 'revision rev-1 is no longer doc1’s evidence',
					document_id: 'doc1',
					revision: 'rev-1',
				};
			},
		});

		const { data } = await loadData('?start=40000');

		expect(data.passage).toBeNull();
		expect(data.passageError).toEqual({
			code: 'stale_revision',
			message: 'revision rev-1 is no longer doc1’s evidence',
		});
	});

	it.each([
		['?rev=rev-1&start=abc&end=140', 'a non-numeric start'],
		['?rev=rev-1&end=140', 'a revision without a start'],
		['?rev=rev-1&start=10&end=1', 'a range that ends before it starts'],
		['?start=-1', 'a negative window start'],
		['?start=1.5', 'a fractional window start'],
	])('refuses %s without reading', async (query) => {
		const calls = serve();

		const { data } = await loadData(query);

		expect(data.request.kind).toBe('invalid');
		expect(calls.read_document).toBeUndefined();
		expect(calls.resolve_citation).toBeUndefined();
	});

	it('treats an empty find as a plain window', async () => {
		const calls = serve();

		const { data } = await loadData('?find=');

		expect(data.request).toEqual({ kind: 'window', startByte: 0 });
		expect(calls.find_in_document).toBeUndefined();
		expect(calls.read_document).toHaveLength(1);
	});

	it('reads nothing for a document whose extraction is still pending', async () => {
		const calls = serve({
			get_document: activeSummary({ status: { status: 'pending' } }),
		});

		const { data } = await loadData();

		expect(calls.get_document_outline).toBeUndefined();
		expect(calls.read_document).toBeUndefined();
		expect(data.outline).toBeNull();
	});

	it('reads nothing for a trashed document', async () => {
		const calls = serve({
			get_document: activeSummary({
				membership: {
					state: 'trashed',
					by: 'journalist-b',
					at: '2024-02-01T08:00:00Z',
				},
			}),
		});

		const { data } = await loadData('?rev=rev-1&start=0&end=10');

		expect(calls.resolve_citation).toBeUndefined();
		expect(data.outline).toBeNull();
	});

	it('keeps a stale citation as a state of the document', async () => {
		serve({
			resolve_citation: () => {
				throw {
					code: 'stale_revision',
					message: 'revision rev-1 is no longer doc1’s evidence',
					document_id: 'doc1',
					revision: 'rev-1',
				};
			},
		});

		const { data } = await loadData('?rev=rev-1&start=0&end=10');

		expect(data.passage).toBeNull();
		expect(data.passageError).toEqual({
			code: 'stale_revision',
			message: 'revision rev-1 is no longer doc1’s evidence',
		});
	});

	it('fails the load when storage itself fails', async () => {
		serve({
			read_document: () => {
				throw { code: 'storage_error', message: 'the store is unavailable' };
			},
		});

		await expect(loadData()).rejects.toEqual({
			code: 'storage_error',
			message: 'the store is unavailable',
		});
	});
});

// =============================================================================
// The page
// =============================================================================

describe('Document reader states', () => {
	it('names the document with a second-level heading and its summary', async () => {
		serve();

		await openReader();

		expect(
			screen.getByRole('heading', { level: 2, name: 'field-notes.pdf' }),
		).toBeVisible();
		expect(screen.queryByRole('heading', { level: 1 })).not.toBeInTheDocument();
		expect(screen.getByText('4 pages')).toBeVisible();
		expect(screen.getByText('journalist-a')).toBeVisible();
	});

	it('links back to the collection’s documents', async () => {
		serve();

		await openReader();

		expect(
			screen.getByRole('link', { name: 'Back to documents' }),
		).toHaveAttribute('href', '/collections/col1/documents');
	});

	it('names a document whose name has not arrived by its id', async () => {
		serve({
			get_document: activeSummary({
				name: null,
				status: { status: 'waiting_for_content' },
			}),
		});

		await openReader();

		expect(
			screen.getByRole('heading', { level: 2, name: 'doc1' }),
		).toBeVisible();
		expect(screen.getByText('Waiting for content')).toBeVisible();
	});

	it('explains waiting for content without assuming only a name is missing', async () => {
		serve({
			// The membership arrived; what is missing is the document's content.
			get_document: activeSummary({
				status: { status: 'waiting_for_content' },
			}),
		});

		await openReader();

		expect(screen.getByText('Waiting for content')).toBeVisible();
		expect(
			screen.getByText(/has not arrived from your peers yet/),
		).toBeVisible();
		expect(
			screen.queryByText(/name and membership have not arrived/),
		).not.toBeInTheDocument();
	});

	it.each([
		[
			'waiting_for_evidence' as const,
			'The text and figures have not downloaded yet.',
		],
	])('distinguishes %s from the other states', async (state, message) => {
		serve({
			get_document: activeSummary({
				status: { status: state },
			}),
		});

		await openReader();

		expect(screen.getByText('Waiting for content')).toBeVisible();
		expect(screen.getByText(message)).toBeVisible();
	});

	it('offers an explicit retry for a failed extraction and names the failure', async () => {
		const calls = serve({
			get_document: activeSummary({
				status: {
					status: 'failed',
					kind: 'corrupt',
					message: 'the file is not a readable document',
				},
			}),
		});

		await openReader();

		expect(screen.getByText('Extraction failed (corrupt)')).toBeVisible();
		expect(
			screen.getByText('the file is not a readable document'),
		).toBeVisible();

		await userEvent.click(
			screen.getByRole('button', { name: 'Retry extraction' }),
		);

		await waitFor(() => expect(calls.retry_extraction).toHaveLength(1));
		expect(calls.retry_extraction[0]).toEqual({
			collectionId: 'col1',
			documentId: 'doc1',
		});
	});

	it('offers to process a pending original', async () => {
		const calls = serve({
			get_document: activeSummary({ status: { status: 'pending' } }),
		});

		await openReader();

		expect(screen.getByText('Not extracted yet')).toBeVisible();

		await userEvent.click(
			screen.getByRole('button', { name: 'Process document' }),
		);

		await waitFor(() => expect(calls.process_pending).toHaveLength(1));
		expect(calls.process_pending[0]).toEqual({
			collectionId: 'col1',
			documentId: 'doc1',
		});
	});

	it('says a trashed document is in the trash and does not offer to open it', async () => {
		serve({
			get_document: activeSummary({
				membership: {
					state: 'trashed',
					by: 'journalist-b',
					at: '2024-02-01T08:00:00Z',
				},
			}),
		});

		await openReader();

		expect(screen.getByText('This document is in the trash')).toBeVisible();
		expect(screen.getByText(/Trashed by journalist-b/)).toBeVisible();
		expect(
			screen.queryByRole('button', { name: 'Open original' }),
		).not.toBeInTheDocument();
	});

	it('shows a blank ready document as having no extractable text', async () => {
		serve({ get_document_outline: outline({ text_bytes: 0 }) });

		await openReader();

		expect(screen.getByText('No extractable text')).toBeVisible();
		expect(
			screen.queryByRole('textbox', { name: 'Find in document' }),
		).toBeNull();
		expect(screen.getByRole('button', { name: 'Open original' })).toBeEnabled();
	});

	it('opens the original whatever the extraction state is', async () => {
		const calls = serve({
			get_document: activeSummary({
				status: {
					status: 'failed',
					kind: 'unsupported',
					message: 'not handled',
				},
			}),
		});

		await openReader();
		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);

		await waitFor(() => expect(calls.open_document_original).toHaveLength(1));
		expect(calls.open_document_original[0]).toEqual({
			collectionId: 'col1',
			documentId: 'doc1',
		});
	});

	it('reports an original that cannot be opened', async () => {
		serve({
			open_document_original: () => {
				throw {
					code: 'waiting_for_content',
					message: 'the original has not downloaded',
				};
			},
		});

		await openReader();
		await userEvent.click(
			screen.getByRole('button', { name: 'Open original' }),
		);

		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to open original: the original has not downloaded',
		);
	});
});

describe('Document reader text', () => {
	it('shows the passage the backend sliced, with its units', async () => {
		serve();

		await openReader();

		expect(screen.getByText('Field notes from the estuary.')).toBeVisible();
		expect(screen.getByText('Bytes 0–120 of 120')).toBeVisible();
		expect(screen.getAllByText('Page 1').length).toBeGreaterThan(0);
	});

	it('shows the cited passage, its highlight and the citation’s units', async () => {
		serve();

		await openReader('?rev=rev-1&start=20&end=40');

		expect(screen.getByText('Cited passage')).toBeVisible();
		expect(document.querySelector('mark')?.textContent).toBe('„kam zweimal“');
	});

	it('says a citation from older evidence is unavailable, and offers the current text', async () => {
		const calls = serve({
			resolve_citation: () => {
				throw {
					code: 'stale_revision',
					message: 'revision rev-1 is no longer doc1’s evidence',
					document_id: 'doc1',
					revision: 'rev-1',
				};
			},
		});

		await openReader('?rev=rev-1&start=20&end=40');

		expect(
			screen.getByText(
				'This citation is from an older version of this document',
			),
		).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Open the current text' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
		// Nothing is remapped, retried or searched for: one citation read, no more.
		expect(calls.resolve_citation).toHaveLength(1);
		expect(calls.read_document).toBeUndefined();
		expect(calls.find_in_document).toBeUndefined();
		expect(document.querySelector('mark')).toBeNull();
	});

	it('says a window changed under it and offers the current text', async () => {
		const calls = serve({
			read_document: () => {
				throw {
					code: 'stale_revision',
					message: 'revision rev-1 is no longer doc1’s evidence',
					document_id: 'doc1',
					revision: 'rev-1',
				};
			},
		});

		await openReader('?start=40000');

		expect(
			screen.getByText('This document changed while this part was loading'),
		).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Open the current text' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
		// One window read, at the outline's revision: nothing is retried or remapped.
		expect(calls.read_document).toHaveLength(1);
		expect(document.querySelector('mark')).toBeNull();
	});

	it('reports a passage the document no longer has, with a way back to the start', async () => {
		serve({
			resolve_citation: () => {
				throw {
					code: 'invalid_range',
					message: 'bytes 900..920 are not a range of the 120-byte text',
				};
			},
		});

		await openReader('?rev=rev-1&start=900&end=920');

		expect(
			screen.getByText('This text position is not part of the document'),
		).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Read from the start' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
	});

	it('shows a malformed link as such instead of reading the document head', async () => {
		serve();

		await openReader('?rev=rev-1&start=abc&end=40');

		expect(
			screen.getByText('This link does not point at readable text'),
		).toBeVisible();
		expect(
			screen.getByRole('link', { name: 'Read from the start' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
	});
});

describe('Document reader windows', () => {
	it('steps forward by the end offset the backend returned', async () => {
		serve({
			read_document: () =>
				windowPassage({
					citation: citation({ start_byte: 0, end_byte: 40000 }),
					segments: [{ text: 'twelve chars', highlight: false }],
					total_bytes: 120_000,
					has_more_after: true,
				}),
		});

		await openReader();

		await userEvent.click(screen.getByRole('button', { name: 'Next part' }));

		expect(goto).toHaveBeenCalledTimes(1);
		const [url, options] = vi.mocked(goto).mock.calls[0];
		expect((url as URL).searchParams.get('start')).toBe('40000');
		expect((url as URL).pathname).toBe('/collections/col1/documents/doc1');
		expect(options).toEqual({ replace: true, reset: false });
	});

	it('cannot step back from the first window', async () => {
		serve();

		await openReader();

		expect(
			screen.getByRole('button', { name: 'Previous part' }),
		).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Next part' })).toBeDisabled();
	});

	it('steps back to a window it showed, never to an offset it computed', async () => {
		serve();
		const { data } = await loadData();
		const rendered = render(DocumentPage, { props: { data, params } });

		await fireEvent.click(screen.getByRole('button', { name: 'Next part' }));

		// The page now shows the window the navigation asked for.
		page.url = readerUrl('?start=120');
		const next = await loadData('?start=120');
		await rendered.rerender({ data: next.data, params });

		await fireEvent.click(
			screen.getByRole('button', { name: 'Previous part' }),
		);

		const [url] = vi.mocked(goto).mock.calls.at(-1)!;
		expect((url as URL).searchParams.get('start')).toBe('0');
	});

	it('forgets window starts remembered for another document', async () => {
		serve({
			read_document: () =>
				windowPassage({
					citation: citation({ start_byte: 40000, end_byte: 72000 }),
					segments: [{ text: 'the next window', highlight: false }],
					total_bytes: 120_000,
					has_more_after: true,
				}),
		});
		const { data } = await loadData('?start=40000');
		const rendered = render(DocumentPage, { props: { data, params } });

		await fireEvent.click(screen.getByRole('button', { name: 'Next part' }));
		expect(
			(vi.mocked(goto).mock.calls[0][0] as URL).searchParams.get('start'),
		).toBe('72000');

		// The reader now shows another document at the same byte: nothing
		// remembered for the first document may be applied to it.
		const otherParams = { collectionId: 'col1', documentId: 'doc2' };
		const url = new URL(
			'http://localhost/collections/col1/documents/doc2?start=72000',
		);
		page.url = url;
		const other = (await load({
			params: otherParams,
			depends: vi.fn(),
			url,
		} as unknown as Parameters<typeof load>[0])) as PageProps['data'];
		await rendered.rerender({ params: otherParams, data: other });

		// The start remembered for the first document is not a start of this one.
		expect(
			screen.getByRole('button', { name: 'Previous part' }),
		).toBeDisabled();
		expect(goto).toHaveBeenCalledTimes(1);
	});

	it('forgets window starts remembered for another revision', async () => {
		serve({
			read_document: () =>
				windowPassage({
					citation: citation({ start_byte: 40000, end_byte: 72000 }),
					segments: [{ text: 'the next window', highlight: false }],
					total_bytes: 120_000,
					has_more_after: true,
				}),
		});
		const { data } = await loadData('?start=40000');
		const rendered = render(DocumentPage, { props: { data, params } });

		await fireEvent.click(screen.getByRole('button', { name: 'Next part' }));

		// New evidence won while the reader was on that window.
		page.url = readerUrl('?start=72000');
		const updated = await loadData('?start=72000');
		await rendered.rerender({
			params,
			data: {
				...updated.data,
				outline: outline({ revision: 'rev-2' }),
				passage: windowPassage({
					citation: citation({
						revision: 'rev-2',
						start_byte: 72000,
						end_byte: 104000,
					}),
					segments: [{ text: 'the updated window', highlight: false }],
					total_bytes: 120_000,
				}),
			},
		});

		expect(
			screen.getByRole('button', { name: 'Previous part' }),
		).toBeDisabled();
	});

	it('does not offer a way back into text it was never shown', async () => {
		serve({
			read_document: () =>
				windowPassage({
					citation: citation({ start_byte: 900_000, end_byte: 932_768 }),
					has_more_before: true,
					has_more_after: false,
				}),
		});

		await openReader('?start=900000');

		expect(
			screen.getByRole('button', { name: 'Previous part' }),
		).toBeDisabled();
		expect(
			screen.getByRole('link', { name: 'Read from the start' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
	});
});

describe('Document reader find', () => {
	it('finds after typing settles, over the whole document', async () => {
		const calls = serve({
			find_in_document: () => [foundPassage(399_000, 'the last line')],
		});
		await openReader();

		vi.useFakeTimers();
		await fireEvent.input(
			screen.getByRole('textbox', { name: 'Find in document' }),
			{ target: { value: 'the last line' } },
		);
		await vi.advanceTimersByTimeAsync(FIND_DEBOUNCE_MS);

		expect(goto).toHaveBeenCalledTimes(1);
		const [url] = vi.mocked(goto).mock.calls[0];
		expect((url as URL).searchParams.get('find')).toBe('the last line');
		expect((url as URL).searchParams.has('match')).toBe(false);
		expect(calls.find_in_document).toBeUndefined();
	});

	it('shows every match the backend returned, including one past the index', async () => {
		serve({
			get_document: activeSummary({ partially_indexed: true }),
			get_document_outline: outline({ partially_indexed: true }),
			find_in_document: () => [foundPassage(399_000, 'the last line')],
		});

		await openReader('?find=the%20last%20line');

		expect(
			screen.getByText('Search covers only part of this document'),
		).toBeVisible();
		expect(screen.getByText('the last line')).toBeVisible();
		expect(screen.getByText('Match 1 of 1')).toBeVisible();
		expect(screen.getByText('1 of 1')).toBeVisible();
	});

	it('steps between matches by their number, keeping the find', async () => {
		serve({
			find_in_document: () => [
				foundPassage(100, 'needle'),
				foundPassage(900, 'needle'),
			],
		});

		await openReader('?find=needle&match=1');

		expect(screen.getByText('1 of 2')).toBeVisible();

		await userEvent.click(screen.getByRole('button', { name: 'Next match' }));

		const [url] = vi.mocked(goto).mock.calls.at(-1)!;
		expect((url as URL).searchParams.get('find')).toBe('needle');
		expect((url as URL).searchParams.get('match')).toBe('2');
	});

	it('says a find found nothing', async () => {
		serve({ find_in_document: () => [] });

		await openReader('?find=missing');

		expect(screen.getAllByText('No matches')).toHaveLength(2);
		expect(
			screen.getByText('Finding searches the whole document, literally.'),
		).toBeVisible();
	});

	it('says when the document cannot be found in at all', async () => {
		serve({
			find_in_document: () => {
				throw {
					code: 'not_extracted',
					message: 'no extraction result yet',
					document_id: 'doc1',
				};
			},
		});

		await openReader('?find=needle');

		expect(screen.getByRole('alert')).toHaveTextContent(
			'no extraction result yet',
		);
	});

	it('clears the find and returns to the passage the URL still names', async () => {
		serve();

		await openReader('?rev=rev-1&start=20&end=40&find=needle');

		await userEvent.click(screen.getByRole('button', { name: 'Clear find' }));

		const [url] = vi.mocked(goto).mock.calls.at(-1)!;
		const target = url as URL;
		expect(target.searchParams.has('find')).toBe(false);
		expect(target.searchParams.has('match')).toBe(false);
		expect(target.searchParams.get('rev')).toBe('rev-1');
		expect(target.searchParams.get('start')).toBe('20');
		expect(target.searchParams.get('end')).toBe('40');
	});
});

describe('Document reader details', () => {
	it('shows the document’s units, figures and how the text was produced', async () => {
		serve({
			get_document_outline: outline({
				figures: [{ occurrence: 0, mime: 'image/png', unit: 2 }],
				diagnostics: {
					method: 'mixed',
					warnings: [
						{ source: 'layout', message: 'Two columns were read as one' },
					],
					ocr_failures: [{ unit: 3, error: 'low confidence', recovered: true }],
				},
			}),
		});

		await openReader();

		expect(screen.getByText('Structure')).toBeVisible();
		expect(screen.getByText('Page 2')).toBeVisible();
		expect(screen.getByText('Figures')).toBeVisible();
		expect(screen.getByText(/Figure 1 · image\/png · Page 2/)).toBeVisible();
		expect(screen.getByRole('button', { name: 'Show figure 1' })).toBeVisible();
		expect(
			screen.getByText(
				'Some text comes from the file and some was read with OCR.',
			),
		).toBeVisible();
		expect(screen.getByText(/Two columns were read as one/)).toBeVisible();
		expect(screen.getByText(/Page 3:/)).toBeVisible();
	});
});
