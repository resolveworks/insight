import {
	getImportCapabilities,
	getPipelineProgress,
	listDocuments,
} from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import {
	pipelineSnapshotCount,
	seedPipelineProgress,
} from '#lib/pipeline.svelte.js';
import type { PageLoad } from './$types';

/** How many documents one listing page requests. */
export const DOCUMENTS_PAGE_SIZE = 25;

/** Which membership view a listing shows. */
export type DocumentsView = 'active' | 'all';

/**
 * A 1-based page number this listing can ask for, defaulting to the first page
 * for absent, fractional, negative or oversized input.
 *
 * A page is only usable when the offset it maps to is still an exact integer:
 * a page large enough to overflow that calculation would otherwise be sent as a
 * rounded offset the backend never listed.
 */
function requestedPage(raw: string | null): number {
	if (raw === null) return 1;
	const parsed = Number(raw);
	if (!Number.isSafeInteger(parsed) || parsed <= 0) return 1;
	if (!Number.isSafeInteger((parsed - 1) * DOCUMENTS_PAGE_SIZE)) return 1;
	return parsed;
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
	// Captured before the read: a snapshot the listener records while this read
	// is in flight is newer than the one it returns and must not be replaced.
	const readAt = pipelineSnapshotCount(params.collectionId);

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
	seedPipelineProgress(params.collectionId, collectionProgress, readAt);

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
