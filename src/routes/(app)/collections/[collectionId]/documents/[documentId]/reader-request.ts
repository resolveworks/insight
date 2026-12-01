/**
 * The reader's URL state.
 *
 * The URL is the only owner of which part of a document is on screen: a cited
 * byte range, a bounded window, or a literal find with the match being shown.
 * Everything here is parsed before any read is made, so a malformed link is
 * reported instead of being read from the start of the document.
 */

/** Bytes of text one window read asks the backend for (its largest passage). */
export const WINDOW_BYTES = 32 * 1024;

/** Bytes of context a citation or a literal find keeps on each side. */
export const CONTEXT_BYTES = 2 * 1024;

/** The most literal matches one find returns. */
export const FIND_LIMIT = 50;

/** What the reader should show for the current URL. */
export type ReaderRequest =
	| { kind: 'window'; startByte: number }
	| { kind: 'citation'; revision: string; startByte: number; endByte: number }
	| { kind: 'find'; query: string; match: number }
	| { kind: 'invalid'; message: string };

const DIGITS = /^[0-9]+$/;

/** A non-negative safe integer, or `null` when the parameter is anything else. */
function byteOffset(raw: string): number | null {
	if (!DIGITS.test(raw)) return null;
	const value = Number(raw);
	return Number.isSafeInteger(value) ? value : null;
}

/** A 1-based match number; anything unusable shows the first match. */
function matchNumber(raw: string | null): number {
	if (raw === null) return 1;
	const value = byteOffset(raw);
	return value === null || value === 0 ? 1 : value;
}

/**
 * Read the reader's state from the URL.
 *
 * `rev`, `start` and `end` name one citation and are parsed together: a link
 * that carries part of a citation is malformed rather than silently read from
 * another position. A find wraps the other views, so clearing it returns to the
 * cited or windowed passage that is still in the URL.
 */
export function parseReaderRequest(params: URLSearchParams): ReaderRequest {
	const find = params.get('find');
	if (find !== null && find.trim() !== '') {
		return {
			kind: 'find',
			query: find,
			match: matchNumber(params.get('match')),
		};
	}

	const revision = params.get('rev');
	const rawStart = params.get('start');
	const rawEnd = params.get('end');

	if (revision !== null || rawEnd !== null) {
		const startByte = rawStart === null ? null : byteOffset(rawStart);
		const endByte = rawEnd === null ? null : byteOffset(rawEnd);
		if (revision === null || revision === '') {
			return {
				kind: 'invalid',
				message:
					'This link names a text range without the version it was taken from.',
			};
		}
		if (startByte === null || endByte === null) {
			return {
				kind: 'invalid',
				message: 'This link does not carry a complete byte range.',
			};
		}
		if (endByte < startByte) {
			return {
				kind: 'invalid',
				message: 'This link cites a range that ends before it starts.',
			};
		}
		return { kind: 'citation', revision, startByte, endByte };
	}

	if (rawStart === null) return { kind: 'window', startByte: 0 };
	const startByte = byteOffset(rawStart);
	if (startByte === null) {
		return {
			kind: 'invalid',
			message: 'This link does not point at a readable text position.',
		};
	}
	return { kind: 'window', startByte };
}
