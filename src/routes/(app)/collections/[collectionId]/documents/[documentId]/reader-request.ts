import type { SourceRange } from '#lib/types/documents.js';

/** The only reader URLs: current, a named extraction, or paired cited ranges. */
export type ReaderRequest =
	| { kind: 'read'; revision: string | null; ranges: SourceRange[] }
	| { kind: 'invalid'; message: string };

function byteOffset(raw: string): number | null {
	const value = Number(raw);
	return /^[0-9]+$/.test(raw) && Number.isSafeInteger(value) ? value : null;
}

/** Preserve range order; the first pair is where the reader scrolls. */
export function parseReaderRequest(params: URLSearchParams): ReaderRequest {
	let revision: string | null = null;
	let start: number | null = null;
	const ranges: SourceRange[] = [];
	const invalid: ReaderRequest = {
		kind: 'invalid',
		message: 'Use one extraction revision and complete, paired byte ranges.',
	};

	for (const [key, value] of params) {
		switch (key) {
			case 'rev':
				if (revision !== null || !value || value.trim() !== value)
					return invalid;
				revision = value;
				break;
			case 'start':
				if (start !== null) return invalid;
				start = byteOffset(value);
				if (start === null) return invalid;
				break;
			case 'end': {
				const end = byteOffset(value);
				if (start === null || end === null || end <= start) return invalid;
				ranges.push({ start_byte: start, end_byte: end });
				start = null;
				break;
			}
			default:
				return invalid;
		}
	}
	if (start !== null || (ranges.length > 0 && revision === null))
		return invalid;
	return { kind: 'read', revision, ranges };
}
