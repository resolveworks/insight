import { resolve } from '$app/paths';
import type {
	Citation,
	DocumentReference,
	FigureRef,
} from '#lib/types/chat.js';

/** This collection's workspace, without a preview selected. */
export function researchHref(collectionId: string): string {
	return resolve(`collections/${encodeURIComponent(collectionId)}/research`);
}

/** Preview the document, pinning passages and figures to their retained revision. */
export function citationHref(
	source: DocumentReference | Citation | FigureRef,
): string {
	const query = new URLSearchParams({ source: source.file_id });
	if ('revision' in source) {
		query.set('rev', source.revision);
		if ('occurrence' in source) {
			query.set('figure', String(source.occurrence));
		} else if (source.start_byte < source.end_byte) {
			query.set('start', String(source.start_byte));
			query.set('end', String(source.end_byte));
		}
	}
	return `${researchHref(source.collection_id)}?${query}`;
}
