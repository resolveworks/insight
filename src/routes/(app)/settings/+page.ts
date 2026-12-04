import { getOcrSettings } from '#lib/api/ocr.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

export const load = (async ({ depends }) => {
	depends(dataKeys.ocr);

	try {
		return { ocr: await getOcrSettings(), ocrError: null };
	} catch (error) {
		return { ocr: null, ocrError: describeError(error) };
	}
}) satisfies PageLoad;
