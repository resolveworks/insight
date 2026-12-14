import type { PipelineProgress, SearchCoverage } from '#lib/types/documents.js';

export function searchCoverage(
	overrides: Partial<SearchCoverage> = {},
): SearchCoverage {
	return {
		catalog: 'ready',
		evidence: 'ready',
		unnamed: 0,
		waiting: 0,
		partial: 0,
		...overrides,
	};
}

export function pipelineProgress(
	collectionId: string,
	overrides: Partial<PipelineProgress> = {},
): PipelineProgress {
	return {
		collection_id: collectionId,
		revision: 1,
		listing_revision: 0,
		active: false,
		import: null,
		search: searchCoverage(),
		...overrides,
	};
}
