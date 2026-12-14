import { getPipelineProgress } from '#lib/api/document.js';
import { startInvalidationListeners } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

export const load = (async () => {
	await startInvalidationListeners();
	return { progress: await getPipelineProgress() };
}) satisfies PageLoad;
