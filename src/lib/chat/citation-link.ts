import { resolve } from '$app/paths';
import type { Citation, FigureRef } from '#lib/types/chat.js';

type SourceAddress = Pick<Citation, 'collection_id' | 'file_id' | 'revision'>;

/** This collection's workspace, without a preview selected. */
export function researchHref(collectionId: string): string {
	return resolve(`collections/${encodeURIComponent(collectionId)}/research`);
}

function sourceQuery(source: SourceAddress): URLSearchParams {
	return new URLSearchParams({
		source: source.file_id,
		rev: source.revision,
	});
}

/** Address the evidence itself, never a file's mutable selection. */
export function citationHref(citation: Citation): string {
	const query = sourceQuery(citation);
	if (citation.start_byte < citation.end_byte) {
		query.set('start', String(citation.start_byte));
		query.set('end', String(citation.end_byte));
	}
	return `${researchHref(citation.collection_id)}?${query}`;
}

/** Open the named figure occurrence within its retained extraction. */
export function figureHref(figure: FigureRef): string {
	const query = sourceQuery(figure);
	query.set('figure', String(figure.occurrence));
	return `${researchHref(figure.collection_id)}?${query}`;
}
