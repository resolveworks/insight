/**
 * Reader vocabulary: how a scoped read's failure and a document's units are
 * named on screen.
 *
 * The backend is the authority on what a reader may show. This module turns the
 * command layer's stable error codes and the extractor's unit kinds into the
 * reader's words; it never derives a byte offset, a page or a media type of its
 * own.
 */
import { describeError } from '#lib/api/provider.js';
import type { UnitKind } from '#lib/types/documents.js';

/** How long a find waits for typing to settle before the page navigates. */
export const FIND_DEBOUNCE_MS = 250;

/** A scoped read refused in a way the reader can name, as the command layer sent it. */
export interface ReaderFailure {
	/** The command layer's stable error code. */
	code: string;
	/** What the read reported. */
	message: string;
}

/**
 * The codes a scoped document read reports as a state of the document rather
 * than as an operational failure: an absent or trashed member, missing
 * evidence, a document without an extraction, a citation from older evidence,
 * and a range that is not the document's text are all states a reader shows.
 */
const READER_STATES = new Set([
	'document_not_found',
	'not_extracted',
	'waiting_for_content',
	'stale_revision',
	'invalid_range',
]);

/**
 * A read failure the reader can render, or `null` for anything else.
 *
 * A storage or internal failure is not a verdict about the document, so the
 * caller rethrows it instead of turning it into a document state.
 */
export function asReaderFailure(error: unknown): ReaderFailure | null {
	if (typeof error !== 'object' || error === null) return null;
	const candidate = error as { code?: unknown; message?: unknown };
	if (typeof candidate.code !== 'string') return null;
	if (typeof candidate.message !== 'string') return null;
	if (!READER_STATES.has(candidate.code)) return null;
	return { code: candidate.code, message: candidate.message };
}

/** A failure's heading and explanation, in the reader's words. */
export interface FailureText {
	title: string;
	message: string;
}

/**
 * Which view reported a failure: a citation the reader followed, or a window
 * of the text it read from an offset.
 */
export type ReaderView = 'citation' | 'window';

/** Name a read failure. The command's own message carries the detail. */
export function describeReaderFailure(
	failure: ReaderFailure,
	view: ReaderView = 'citation',
): FailureText {
	switch (failure.code) {
		case 'stale_revision':
			return view === 'citation'
				? {
						title: 'This citation is from an older version of this document',
						message:
							'The quoted text is no longer this document’s content, so its position is not applied to the current text.',
					}
				: {
						title: 'This document changed while this part was loading',
						message:
							'The text on screen was read from a version that is no longer current, so it was not shown. Reading the document again shows its current text.',
					};
		case 'invalid_range':
			return {
				title: 'This text position is not part of the document',
				message: failure.message,
			};
		case 'not_extracted':
			return {
				title: 'This document has no readable text',
				message: failure.message,
			};
		case 'waiting_for_content':
			return {
				title: 'Waiting for content',
				message: failure.message,
			};
		case 'document_not_found':
			return {
				title: 'This document is not available',
				message: failure.message,
			};
		default:
			return {
				title: 'This part of the document could not be read',
				message: failure.message,
			};
	}
}

/** Why a figure's bytes could not be shown, in the reader's words. */
export function figureErrorMessage(error: unknown): string {
	const failure = asReaderFailure(error);
	switch (failure?.code) {
		case 'stale_revision':
			return 'This figure belongs to an older version of the document.';
		case 'waiting_for_content':
			return 'This figure has not downloaded yet.';
		case 'document_not_found':
			return 'This document is not in this collection any more.';
		case 'invalid_range':
		case 'not_extracted':
			return 'This document has no figure at that position.';
		default:
			break;
	}
	const code =
		typeof error === 'object' && error !== null && 'code' in error
			? (error as { code: unknown }).code
			: null;
	if (code === 'figure_too_large') {
		return 'This figure is too large to show here.';
	}
	return `The figure could not be loaded: ${describeError(error)}`;
}

/** One unit, as the extractor numbered it. */
export interface UnitLabelLike {
	/** 1-based unit number. */
	number: number;
	/** A spreadsheet sheet's display name, when the extractor supplied one. */
	sheet?: string | null;
}

const NOUNS: Record<UnitKind, [string, string]> = {
	page: ['page', 'pages'],
	slide: ['slide', 'slides'],
	sheet: ['sheet', 'sheets'],
};

/** The plural noun for a count of a document's units. */
export function unitNoun(kind: UnitKind, count: number): string {
	const [one, many] = NOUNS[kind];
	return count === 1 ? one : many;
}

/**
 * A unit's label, from the extractor's own numbering.
 *
 * A document the extractor did not divide into units keeps the plain number:
 * nothing is named a page that the extractor did not report as one.
 */
export function unitLabel(
	kind: UnitKind | undefined,
	label: UnitLabelLike,
): string {
	switch (kind) {
		case 'page':
			return `Page ${label.number}`;
		case 'slide':
			return `Slide ${label.number}`;
		case 'sheet':
			return label.sheet ? `Sheet ${label.sheet}` : `Sheet ${label.number}`;
		default:
			return `Unit ${label.number}`;
	}
}
