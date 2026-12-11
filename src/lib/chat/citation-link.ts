import { resolve } from '$app/paths';
import type { Citation, FigureRef } from '#lib/types/chat.js';
import type { SourceRange } from '#lib/types/documents.js';

type SourceAddress = Pick<
	Citation,
	'collection_id' | 'document_id' | 'revision'
>;

/** This collection's workspace, without a preview selected. */
export function researchHref(collectionId: string): string {
	return resolve(`collections/${encodeURIComponent(collectionId)}/research`);
}

function sourceQuery(source: SourceAddress): URLSearchParams {
	return new URLSearchParams({
		source: source.document_id,
		rev: source.revision,
	});
}

/** Address the evidence itself, never a document's mutable selection. */
export function citationHref(
	citation: Citation,
	ranges: SourceRange[] = citation.start_byte < citation.end_byte
		? [citation]
		: [],
): string {
	const query = sourceQuery(citation);
	for (const range of ranges) {
		query.append('start', String(range.start_byte));
		query.append('end', String(range.end_byte));
	}
	return `${researchHref(citation.collection_id)}?${query}`;
}

/** Open the named figure occurrence within its retained extraction. */
export function figureHref(figure: FigureRef): string {
	const query = sourceQuery(figure);
	query.set('figure', String(figure.occurrence));
	return `${researchHref(figure.collection_id)}?${query}`;
}
