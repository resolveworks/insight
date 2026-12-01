import {
	getImportCapabilities,
	getPipelineProgress,
	listDocuments,
} from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import { seedPipelineProgress } from '#lib/pipeline.svelte.js';
import type { PageLoad } from './$types';

/** How many documents one listing page requests. */
export const DOCUMENTS_PAGE_SIZE = 25;

/** Which membership view a listing shows. */
export type DocumentsView = 'active' | 'all';

/** A 1-based page number, defaulting to the first page for absent or bad input. */
function requestedPage(raw: string | null): number {
	if (raw === null) return 1;
	const parsed = Number(raw);
	return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : 1;
}

/**
 * Read one bounded page of the listing, the import capabilities this build
 * actually exposes, and the collection's current pipeline progress. The page
 * is a server read, not a list accumulated in the client: a peer change
 * invalidates `app:collection:<id>` and re-reads exactly the requested page.
 */
export const load: PageLoad = async ({ params, url, depends }) => {
	depends(dataKeys.collection(params.collectionId));

	const view: DocumentsView =
		url.searchParams.get('view') === 'all' ? 'all' : 'active';
	const page = requestedPage(url.searchParams.get('page'));
	const offset = (page - 1) * DOCUMENTS_PAGE_SIZE;

	const [listing, capabilities, progress] = await Promise.all([
		listDocuments(
			params.collectionId,
			view === 'all',
			offset,
			DOCUMENTS_PAGE_SIZE,
		),
		getImportCapabilities(),
		getPipelineProgress(),
	]);
	const collectionProgress = progress.find(
		(candidate) => candidate.collection_id === params.collectionId,
	);
	seedPipelineProgress(params.collectionId, collectionProgress);

	return {
		view,
		page,
		pageSize: DOCUMENTS_PAGE_SIZE,
		total: listing.total,
		documents: listing.documents,
		capabilities,
		progress: collectionProgress,
	};
};
