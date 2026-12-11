import { getDocumentExtraction } from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';
import type { SourceRange } from '#lib/types/documents.js';
import type { PageLoad } from './$types';

function parseSource(params: URLSearchParams) {
	const invalid = () =>
		new Error(
			'Use one source, a retained revision, and paired byte ranges or one figure.',
		);
	const one = (key: string) => {
		const values = params.getAll(key);
		if (values.length !== 1 || !values[0] || values[0].trim() !== values[0])
			throw invalid();
		return values[0];
	};
	const number = (raw: string) => {
		const value = Number(raw);
		if (!/^\d+$/.test(raw) || !Number.isSafeInteger(value)) throw invalid();
		return value;
	};

	const documentId = one('source');
	const revision = one('rev');
	const figure = params.has('figure') ? number(one('figure')) : null;
	const ranges: SourceRange[] = [];
	let start: number | null = null;
	for (const [key, value] of params) {
		if (key === 'start') {
			if (start !== null || figure !== null) throw invalid();
			start = number(value);
		} else if (key === 'end') {
			const end = number(value);
			if (start === null || end <= start) throw invalid();
			ranges.push({ start_byte: start, end_byte: end });
			start = null;
		}
	}
	if (start !== null) throw invalid();
	return { documentId, revision, ranges, figure };
}

async function readSource(collectionId: string, params: URLSearchParams) {
	try {
		const { documentId, revision, ranges, figure } = parseSource(params);
		const extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			revision,
			ranges,
		);
		return {
			kind: 'extraction' as const,
			extraction,
			ranges,
			figure: figure ?? undefined,
		};
	} catch (error) {
		return {
			kind: 'error' as const,
			message: `Failed to open source: ${describeError(error)}`,
		};
	}
}

export const load = (({ params, url }) => {
	const { collectionId } = params;
	const query = url.search;
	const search = new URLSearchParams(query);
	// The address names an immutable revision. Conversation and collection
	// refreshes must not interrupt reading it or jump back to the quote.
	return {
		source: search.has('source')
			? { query, content: readSource(collectionId, search) }
			: null,
	};
}) satisfies PageLoad;
