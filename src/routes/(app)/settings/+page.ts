import { getOcrSettings } from '#lib/api/ocr.js';
import { describeError } from '#lib/api/error.js';
import { listProviders } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

export const load = (async ({ depends }) => {
	depends(dataKeys.ocr, dataKeys.provider);

	const [ocr, catalog] = await Promise.allSettled([
		getOcrSettings(),
		listProviders(),
	]);
	return {
		ocr: ocr.status === 'fulfilled' ? ocr.value : null,
		ocrError: ocr.status === 'rejected' ? describeError(ocr.reason) : null,
		providers: catalog.status === 'fulfilled' ? catalog.value : [],
		providersError:
			catalog.status === 'rejected' ? describeError(catalog.reason) : null,
	};
}) satisfies PageLoad;
