import {
	getImportCapabilities,
	getImportFailures,
	listDocuments,
} from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

/** How many documents one listing page requests. */
const DOCUMENTS_PAGE_SIZE = 25;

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

/** Read one bounded page of filename matches and the latest import failures. */
export const load = (async ({ params, url, depends }) => {
	depends(dataKeys.collection(params.collectionId));
	depends(dataKeys.listing(params.collectionId));

	const view: DocumentsView =
		url.searchParams.get('view') === 'all' ? 'all' : 'active';
	const query = url.searchParams.get('q') ?? '';
	const page = requestedPage(url.searchParams.get('page'));
	const offset = (page - 1) * DOCUMENTS_PAGE_SIZE;
	const [listing, capabilities, failures] = await Promise.all([
		listDocuments(
			params.collectionId,
			query.trim(),
			view === 'all',
			offset,
			DOCUMENTS_PAGE_SIZE,
		),
		getImportCapabilities(),
		getImportFailures(params.collectionId),
	]);

	return {
		view,
		query,
		page,
		pageSize: DOCUMENTS_PAGE_SIZE,
		total: listing.total,
		documents: listing.documents,
		capabilities,
		failures,
	};
}) satisfies PageLoad;
