import { dataKeys } from '#lib/invalidation.js';
import {
	findInDocument,
	getDocument,
	getDocumentOutline,
	readDocument,
	resolveCitation,
} from '#lib/api/document.js';
import {
	asReaderFailure,
	type ReaderFailure,
} from '#lib/components/document-reader.js';
import type { Citation } from '#lib/types/chat.js';
import type {
	DocumentOutline,
	DocumentSummary,
	Passage,
} from '#lib/types/documents.js';
import {
	CONTEXT_BYTES,
	FIND_LIMIT,
	parseReaderRequest,
	WINDOW_BYTES,
	type ReaderRequest,
} from './reader-request.js';
import type { PageLoad } from './$types';

/** Everything the reader page renders, read for the URL it was asked for. */
export interface ReaderData {
	summary: DocumentSummary;
	/** The reader projection, when the document has readable evidence. */
	outline: DocumentOutline | null;
	outlineError: ReaderFailure | null;
	/** What the URL asked for. */
	request: ReaderRequest;
	/** The passage on screen, for a cited range or a text window. */
	passage: Passage | null;
	passageError: ReaderFailure | null;
	/** Every literal match the backend returned, for a find. */
	matches: Passage[] | null;
	findError: ReaderFailure | null;
	/** The most matches one find returns, so the page can say it was truncated. */
	findLimit: number;
}

type Attempted<T> =
	{ value: T; error: null } | { value: null; error: ReaderFailure };

/**
 * Run a scoped read, keeping the states a reader can name and rethrowing
 * everything else: a storage failure is not a verdict about the document.
 */
async function attempt<T>(read: () => Promise<T>): Promise<Attempted<T>> {
	try {
		return { value: await read(), error: null };
	} catch (error) {
		const failure = asReaderFailure(error);
		if (failure === null) throw error;
		return { value: null, error: failure };
	}
}

/** Whether this document can be read right now, as its summary reports it. */
function isReadable(summary: DocumentSummary): boolean {
	return (
		summary.membership?.state === 'active' && summary.status.status === 'ready'
	);
}

function citationOf(
	collectionId: string,
	documentId: string,
	documentName: string,
	request: Extract<ReaderRequest, { kind: 'citation' }>,
): Citation {
	return {
		collection_id: collectionId,
		document_id: documentId,
		document_name: documentName,
		revision: request.revision,
		start_byte: request.startByte,
		end_byte: request.endByte,
	};
}

/**
 * Load a document's reader view.
 *
 * The summary says what the document is and what state its evidence is in, so a
 * member whose content has not synced, a pending extraction, a failed one and a
 * trashed one are all reported without a read. Only a readable document is
 * asked for its outline, and exactly one read follows: the citation the URL
 * names, the window it starts at, or the literal find it asks for.
 */
export const load: PageLoad = async ({ params, depends, url }) => {
	depends(dataKeys.collection(params.collectionId));

	const collectionId = params.collectionId;
	const documentId = params.documentId;
	const request = parseReaderRequest(url.searchParams);
	const summary = await getDocument(collectionId, documentId);
	const nothingRead: Omit<ReaderData, 'summary' | 'request'> = {
		outline: null,
		outlineError: null,
		passage: null,
		passageError: null,
		matches: null,
		findError: null,
		findLimit: FIND_LIMIT,
	};

	if (request.kind === 'invalid' || !isReadable(summary)) {
		return { summary, request, ...nothingRead };
	}

	const outlineRead = await attempt(() =>
		getDocumentOutline(collectionId, documentId),
	);
	if (outlineRead.error !== null) {
		return {
			summary,
			request,
			...nothingRead,
			outlineError: outlineRead.error,
		};
	}
	const outline = outlineRead.value;
	const base = {
		summary,
		request,
		outline,
		outlineError: null,
		passage: null,
		passageError: null,
		matches: null,
		findError: null,
		findLimit: FIND_LIMIT,
	};

	if (request.kind === 'find') {
		const found = await attempt(() =>
			findInDocument(
				collectionId,
				documentId,
				request.query,
				FIND_LIMIT,
				CONTEXT_BYTES,
			),
		);
		return { ...base, matches: found.value, findError: found.error };
	}

	// The window is read from the revision the outline described, so text and
	// diagnostics on screen are always the same evidence: an extraction that
	// publishes new evidence in between is refused as stale, never mixed in.
	const read = await attempt(() =>
		request.kind === 'citation'
			? resolveCitation(
					collectionId,
					citationOf(collectionId, documentId, outline.name, request),
					CONTEXT_BYTES,
				)
			: readDocument(
					collectionId,
					documentId,
					outline.revision,
					request.startByte,
					WINDOW_BYTES,
				),
	);
	return { ...base, passage: read.value, passageError: read.error };
};
