import { getImportFailures } from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

/** Read retained failures independently of the collection and filename listing. */
export const load = (async ({ params, depends }) => {
	depends(dataKeys.importFailures(params.collectionId));
	return { failures: await getImportFailures(params.collectionId) };
}) satisfies LayoutLoad;
