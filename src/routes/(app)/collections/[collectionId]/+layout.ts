import { error } from '@sveltejs/kit';
import { getPipelineProgress } from '#lib/api/document.js';
import { dataKeys } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

export const load: LayoutLoad = async ({ params, depends, parent }) => {
	depends(dataKeys.collection(params.collectionId));

	const { collections } = await parent();
	const collection = collections.find(
		(candidate) => candidate.id === params.collectionId,
	);
	if (!collection) error(404, 'Collection not found');

	const snapshots = await getPipelineProgress();
	const progress = snapshots.find(
		(snapshot) => snapshot.collection_id === params.collectionId,
	);
	return { collection, progress };
};
