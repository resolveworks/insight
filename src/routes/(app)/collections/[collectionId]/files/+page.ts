import { listFiles } from '#lib/api/file.js';
import { dataKeys } from '#lib/invalidation.js';
import { FILE_WINDOW_SIZE } from './file-viewport.svelte.js';
import type { PageLoad } from './$types';

/** Which membership view a listing shows. */
export type FilesView = 'files' | 'trash';

/** Read the initial filename window. */
export const load = (async ({ params, url, depends }) => {
	depends(dataKeys.collection(params.collectionId));
	depends(dataKeys.listing(params.collectionId));

	const view: FilesView =
		url.searchParams.get('view') === 'trash' ? 'trash' : 'files';
	const query = url.searchParams.get('q') ?? '';
	const listing = await listFiles(
		params.collectionId,
		query.trim(),
		view === 'trash',
		0,
		FILE_WINDOW_SIZE,
	);

	// Only an empty, unfiltered default view is ambiguous: all files may be in Trash.
	const trashOnly =
		view === 'files' &&
		!query.trim() &&
		listing.total === 0 &&
		(await listFiles(params.collectionId, '', true, 0, 0)).total > 0;

	return { view, query, listing, trashOnly };
}) satisfies PageLoad;
