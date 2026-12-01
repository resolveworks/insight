/**
 * The chat citation path, end to end across the frontend boundary.
 *
 * A tool result carries stored evidence references; the conversation renders
 * them as links; following such a link is the reader's URL state, and the
 * reader load resolves the exact revision and byte range it names. The reader
 * never derives a page, searches for a filename or slices text: Rust returns the
 * segments, and those are what the user sees.
 */
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, cleanup } from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { page } from '$app/state';
import EvidenceReferences from '#lib/components/EvidenceReferences.svelte';
import { load } from './+page';
import DocumentPage from './+page.svelte';
import type { PageProps } from './$types';
import type { Citation, EvidenceRef } from '#lib/types/chat.js';
import type {
	DocumentOutline,
	DocumentSummary,
	Passage,
} from '#lib/types/documents.js';

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async () => () => {}),
}));

/** One extracted passage, and where the cited words sit in it. */
const TEXT = 'the tide „kam zweimal“ at dusk';
const encoder = new TextEncoder();
const PREFIX = 'the tide ';
const QUOTE = '„kam zweimal“';
const START = encoder.encode(PREFIX).length;
const END = encoder.encode(PREFIX + QUOTE).length;

const params = { collectionId: 'col1', documentId: 'doc1' };

function summary(overrides: Partial<DocumentSummary> = {}): DocumentSummary {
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
		locations: [{ number: 2, start: 0, end: END, sheet: null }],
		figures: [],
		diagnostics: { method: 'native' },
		text_bytes: encoder.encode(TEXT).length,
		partially_indexed: false,
		...overrides,
	};
}

/** The citation the chat tool stored with its result. */
const storedCitation: Citation = {
	collection_id: 'col1',
	document_id: 'doc1',
	document_name: 'field-notes.pdf',
	revision: 'rev-1',
	start_byte: START,
	end_byte: END,
};

const evidence: EvidenceRef[] = [{ citation: storedCitation, quote: QUOTE }];

/** What Rust returns for that citation: its own segments, already sliced. */
function citedPassage(): Passage {
	return {
		citation: storedCitation,
		segments: [
			{ text: PREFIX, highlight: false },
			{ text: QUOTE, highlight: true },
			{ text: ' at dusk', highlight: false },
		],
		unit_kind: 'page',
		labels: [{ number: 2 }],
		total_bytes: encoder.encode(TEXT).length,
		has_more_before: false,
		has_more_after: false,
		figures: [],
	};
}

type Handler = unknown | ((payload: unknown) => unknown);

/** Answer the reader's commands, recording what each one was asked for. */
function serve(overrides: Record<string, Handler> = {}) {
	const calls: Record<string, unknown[]> = {};
	const handlers: Record<string, Handler> = {
		get_document: summary(),
		get_document_outline: outline(),
		resolve_citation: () => citedPassage(),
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

/** The link the conversation renders for its stored evidence. */
function linkFromConversation(): URL {
	render(EvidenceReferences, { props: { evidence } });
	const href = screen
		.getByRole('link', { name: /field-notes\.pdf/ })
		.getAttribute('href');
	// The conversation is behind the reader now: what the user follows is its href.
	cleanup();
	if (href === null) throw new Error('the reference rendered no link');
	return new URL(href, 'http://localhost');
}

/** Follow that link the way the app does: the URL is the reader's state. */
async function openLinkedCitation(
	url: URL,
	overrides: Record<string, Handler> = {},
) {
	const calls = serve(overrides);
	page.url = url;
	const data = (await load({
		params,
		depends: vi.fn(),
		url,
	} as unknown as Parameters<typeof load>[0])) as PageProps['data'];
	render(DocumentPage, { props: { data, params } });
	return calls;
}

beforeEach(() => {
	page.url = new URL('http://localhost/collections/col1/documents/doc1');
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

describe('Chat citation click-through', () => {
	it('opens the passage a stored reference links to, exactly as Rust sliced it', async () => {
		const url = linkFromConversation();

		expect(url.pathname).toBe('/collections/col1/documents/doc1');
		expect(url.searchParams.get('rev')).toBe('rev-1');

		const calls = await openLinkedCitation(url);

		// The link's collection, document, revision and range travel verbatim.
		expect(calls.resolve_citation).toEqual([
			{
				collectionId: 'col1',
				citation: storedCitation,
				contextBytes: 2048,
			},
		]);
		const mark = document.querySelector('mark');
		expect(mark?.textContent).toBe(QUOTE);
		expect(mark).toHaveAttribute('data-highlight', 'true');
		// The rest of the passage is the backend's text, not a re-slice of it.
		expect(screen.getByText(/the tide/)).toBeInTheDocument();
		expect(screen.getByText(/at dusk/)).toBeInTheDocument();
		expect(screen.getAllByText('Page 2').length).toBeGreaterThan(0);
		expect(screen.getByText('Cited passage')).toBeVisible();
	});

	it('says a reference from older evidence is unavailable and offers the current text', async () => {
		const url = linkFromConversation();

		const calls = await openLinkedCitation(url, {
			resolve_citation: () => {
				throw {
					code: 'stale_revision',
					message: 'revision rev-1 is no longer doc1’s evidence',
					document_id: 'doc1',
					revision: 'rev-1',
				};
			},
		});

		expect(
			screen.getByText(
				'This citation is from an older version of this document',
			),
		).toBeVisible();
		// Recovery is the current text, never the old offsets on new evidence.
		expect(
			screen.getByRole('link', { name: 'Open the current text' }),
		).toHaveAttribute('href', '/collections/col1/documents/doc1');
		expect(document.querySelector('mark')).toBeNull();
		expect(calls.resolve_citation).toHaveLength(1);
	});

	it('says a reference is waiting for content that has not downloaded', async () => {
		const url = linkFromConversation();

		await openLinkedCitation(url, {
			resolve_citation: () => {
				throw {
					code: 'waiting_for_content',
					message: 'document doc1’s content has not downloaded yet',
					document_id: 'doc1',
				};
			},
		});

		expect(screen.getByText('Waiting for content')).toBeVisible();
		expect(
			screen.getByText('document doc1’s content has not downloaded yet'),
		).toBeVisible();
		expect(document.querySelector('mark')).toBeNull();
	});

	it('says a cited document has no text instead of showing an empty passage', async () => {
		const url = linkFromConversation();

		await openLinkedCitation(url, {
			get_document_outline: outline({ text_bytes: 0, locations: [] }),
		});

		expect(screen.getByText('No extractable text')).toBeVisible();
		expect(document.querySelector('mark')).toBeNull();
		expect(screen.queryByText('Cited passage')).not.toBeInTheDocument();
	});
});
