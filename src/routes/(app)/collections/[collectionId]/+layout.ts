import { error } from '@sveltejs/kit';
import { getCollectionSearchReadiness } from '#lib/api/collection.js';
import { getPipelineProgress } from '#lib/api/document.js';
import { dataKeys, startInvalidationListeners } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

export const load: LayoutLoad = async ({ params, depends, parent }) => {
	depends(dataKeys.collection(params.collectionId));

	const { collections } = await parent();
	const collection = collections.find(
		(candidate) => candidate.id === params.collectionId,
	);
	if (!collection) error(404, 'Collection not found');

	// Register before reading, so an import that changes during this read is
	// either in the snapshot or delivered through the app-wide listener.
	await startInvalidationListeners();
	const [searchReady, snapshots] = await Promise.all([
		getCollectionSearchReadiness(params.collectionId),
		getPipelineProgress(),
	]);
	const progress = snapshots.find(
		(snapshot) => snapshot.collection_id === params.collectionId,
	);
	return { collection, progress, searchReady };
};
