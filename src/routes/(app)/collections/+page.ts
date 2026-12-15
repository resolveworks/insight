import { getPipelineProgress } from '#lib/api/document.js';
import type { PageLoad } from './$types';

export const load = (async () => {
	return { progress: await getPipelineProgress() };
}) satisfies PageLoad;
