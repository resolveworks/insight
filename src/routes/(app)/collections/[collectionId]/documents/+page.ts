import { listDocuments } from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import { DOCUMENT_WINDOW_SIZE } from './document-viewport.svelte.js';
import type { PageLoad } from './$types';

/** Which membership view a listing shows. */
export type DocumentsView = 'documents' | 'trash';

/** Read the initial filename window. */
export const load = (async ({ params, url, depends }) => {
	depends(dataKeys.collection(params.collectionId));
	depends(dataKeys.listing(params.collectionId));

	const view: DocumentsView =
		url.searchParams.get('view') === 'trash' ? 'trash' : 'documents';
	const query = url.searchParams.get('q') ?? '';
	const listing = await listDocuments(
		params.collectionId,
		query.trim(),
		view === 'trash',
		0,
		DOCUMENT_WINDOW_SIZE,
	);

	// Only an empty, unfiltered default view is ambiguous: all files may be in Trash.
	const trashOnly =
		view === 'documents' &&
		!query.trim() &&
		listing.total === 0 &&
		(await listDocuments(params.collectionId, '', true, 0, 0)).total > 0;

	return { view, query, listing, trashOnly };
}) satisfies PageLoad;
