import { SvelteMap } from 'svelte/reactivity';
import type { PipelineProgress, SearchCoverage } from '#lib/types/documents.js';

const COMPLETE_DISPLAY_MS = 4_000;

interface DisplayProgress {
	snapshot: PipelineProgress;
	completeUntil: number | null;
}

const byCollection = new SvelteMap<string, DisplayProgress>();

/** Merge a Rust snapshot by revision, returning the accepted change, if any. */
export function mergePipelineProgress(
	snapshot: PipelineProgress,
): { previous: PipelineProgress | undefined } | null {
	const current = byCollection.get(snapshot.collection_id);
	const previous = current?.snapshot;
	if (previous && snapshot.revision <= previous.revision) return null;

	const activity = snapshot.import;
	const sameImport =
		activity !== null &&
		current !== undefined &&
		activity.id === previous?.import?.id;
	let completeUntil = sameImport ? current.completeUntil : null;
	if (
		activity &&
		!activity.active &&
		activity.failed_to_import === 0 &&
		(!sameImport || previous?.import?.active)
	) {
		completeUntil = Date.now() + COMPLETE_DISPLAY_MS;
	}
	byCollection.set(snapshot.collection_id, { snapshot, completeUntil });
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
export function importCompleteUntil(collectionId: string): number | null {
	return byCollection.get(collectionId)?.completeUntil ?? null;
}
