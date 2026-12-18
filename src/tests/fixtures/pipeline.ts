import type {
	ExtractionProgress,
	PipelineProgress,
	SearchCoverage,
} from '#lib/types/documents.js';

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
		reextraction: null,
		import: null,
		search: searchCoverage(),
		...overrides,
	};
}

export function importing(
	collectionId: string,
): PipelineProgress & { import: ExtractionProgress } {
	return {
		collection_id: collectionId,
		revision: 1,
		listing_revision: 0,
		search: searchCoverage(),
		active: true,
		reextraction: null,
		import: {
			id: 8,
			total: 1000,
			done: 0,
			active: true,
			failed: 0,
			skipped: 0,
			first_error: null,
			reading: null,
		},
	};
}

export function reextracting(
	collectionId: string,
	total = 1,
): PipelineProgress & { reextraction: ExtractionProgress } {
	return {
		...pipelineProgress(collectionId, { active: true }),
		reextraction: {
			id: 5,
			total,
			done: 0,
			active: true,
			failed: 0,
			skipped: 0,
			first_error: null,
			reading: null,
		},
	};
}
