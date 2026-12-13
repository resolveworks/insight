import { getImportFailures } from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

/** Import failures belong to the collection, not the current filename query or filter. */
export const load = (async ({ params, depends }) => {
	depends(
		dataKeys.collection(params.collectionId),
		dataKeys.listing(params.collectionId),
	);
	return { failures: await getImportFailures(params.collectionId) };
}) satisfies LayoutLoad;
