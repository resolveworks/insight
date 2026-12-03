import { resolve } from '$app/paths';
import type { Citation, FigureRef } from '#lib/types/chat.js';
import type { SourceRange } from '#lib/types/documents.js';

type SourceAddress = Pick<
	Citation,
	'collection_id' | 'document_id' | 'revision'
>;

function extractionPath(source: SourceAddress): string {
	return resolve(
		`collections/${encodeURIComponent(source.collection_id)}/documents/${encodeURIComponent(source.document_id)}`,
	);
}

/** Address the evidence itself, never a document's mutable selection. */
export function citationHref(
	citation: Citation,
	ranges: SourceRange[] = citation.start_byte < citation.end_byte
		? [citation]
		: [],
): string {
	const query = new URLSearchParams({ rev: citation.revision });
	for (const range of ranges) {
		query.append('start', String(range.start_byte));
		query.append('end', String(range.end_byte));
	}
	return `${extractionPath(citation)}?${query}`;
}

export function figureHref(figure: FigureRef): string {
	const query = new URLSearchParams({ rev: figure.revision });
	return `${extractionPath(figure)}?${query}#figure-${figure.occurrence}`;
}
