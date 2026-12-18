import { getUpdateStatus } from '#lib/api/updates.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

// Read local preferences only. The network check must never gate startup.
export const load = (async ({ depends }) => {
	depends(dataKeys.updates);
	try {
		return { updates: await getUpdateStatus() };
	} catch (error) {
		return { updateError: describeError(error) };
	}
}) satisfies LayoutLoad;
