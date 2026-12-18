import { SvelteMap } from 'svelte/reactivity';
import type { PipelineProgress, SearchCoverage } from '#lib/types/documents.js';

const COMPLETE_DISPLAY_MS = 4_000;

export type ActivityKind = 'import' | 'reextraction';

interface DisplayProgress {
	snapshot: PipelineProgress;
	completeUntil: Record<ActivityKind, number | null>;
}

const byCollection = new SvelteMap<string, DisplayProgress>();

/** Merge a Rust snapshot by revision, returning the accepted change, if any. */
export function mergePipelineProgress(
	snapshot: PipelineProgress,
): { previous: PipelineProgress | undefined } | null {
	const current = byCollection.get(snapshot.collection_id);
	const previous = current?.snapshot;
	if (previous && snapshot.revision <= previous.revision) return null;

	function expiry(kind: ActivityKind): number | null {
		const activity = snapshot[kind];
		if (!activity || activity.active || activity.failed || activity.skipped)
			return null;
		const prior = previous?.[kind];
		if (current && prior?.id === activity.id && !prior.active)
			return current.completeUntil[kind];
		return Date.now() + COMPLETE_DISPLAY_MS;
	}
	byCollection.set(snapshot.collection_id, {
		snapshot,
		completeUntil: {
			import: expiry('import'),
			reextraction: expiry('reextraction'),
		},
	});
	return { previous };
}

/** The latest active or retained progress for a collection. */
export function pipelineProgressFor(
	collectionId: string,
): PipelineProgress | undefined {
	return byCollection.get(collectionId)?.snapshot;
}

/** Whether filename results are complete enough to count or select all. */
export function isCatalogComplete(search: SearchCoverage | undefined): boolean {
	return !search || (search.catalog === 'ready' && search.unnamed === 0);
}

/** When the clean completion message should expire, even across navigation. */
export function activityCompleteUntil(
	collectionId: string,
	kind: ActivityKind,
): number | null {
	return byCollection.get(collectionId)?.completeUntil[kind] ?? null;
}
