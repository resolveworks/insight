import {
	getImportCapabilities,
	getImportFailures,
	listDocuments,
} from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import { DOCUMENT_WINDOW_SIZE } from './document-viewport.svelte.js';
import type { PageLoad } from './$types';

/** Which membership view a listing shows. */
export type DocumentsView = 'active' | 'all';

/** Read the initial filename window and the latest import failures. */
export const load = (async ({ params, url, depends }) => {
	depends(dataKeys.collection(params.collectionId));
	depends(dataKeys.listing(params.collectionId));

	const view: DocumentsView =
		url.searchParams.get('view') === 'all' ? 'all' : 'active';
	const query = url.searchParams.get('q') ?? '';
	const [listing, capabilities, failures] = await Promise.all([
		listDocuments(
			params.collectionId,
			query.trim(),
			view === 'all',
			0,
			DOCUMENT_WINDOW_SIZE,
		),
		getImportCapabilities(),
		getImportFailures(params.collectionId),
	]);

	return { view, query, listing, capabilities, failures };
}) satisfies PageLoad;
