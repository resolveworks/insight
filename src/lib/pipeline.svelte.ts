/**
 * Shared pipeline display state.
 *
 * Progress is a display signal, not storage truth: it says which collection is
 * still working, and an idle snapshot ends the display. `invalidation.ts` is
 * the only consumer of the backend's `pipeline-progress` event and records
 * snapshots here; a route seeds the initial read it already performs. No
 * component listens for the event on its own.
 */
import type { PipelineProgress } from '#lib/types/documents.js';
import { pipelineIsActive } from './pipeline.js';

let byCollection = $state<Record<string, PipelineProgress>>({});

/**
 * How many listener snapshots have been recorded per collection.
 *
 * A route reads progress while it loads, and the listener can record a newer
 * snapshot before that read returns: the count is captured before the read so
 * the older snapshot never replaces the newer one. It is ordering information
 * about display state, never a merge of what storage holds.
 */
let listenerSnapshots: Record<string, number> = {};

/** The listener's snapshot count for a collection, read before a route read. */
export function pipelineSnapshotCount(collectionId: string): number {
	return listenerSnapshots[collectionId] ?? 0;
}

/**
 * Replace one collection's display state; an idle snapshot removes it.
 *
 * `readAt` is the snapshot count the caller saw before it read progress: when
 * the listener has recorded a snapshot since, that snapshot is newer than the
 * one being seeded and the seed is dropped.
 */
export function seedPipelineProgress(
	collectionId: string,
	progress: PipelineProgress | undefined,
	readAt: number = pipelineSnapshotCount(collectionId),
): void {
	if (readAt !== pipelineSnapshotCount(collectionId)) return;
	if (progress === undefined || !pipelineIsActive(progress)) {
		if (!(collectionId in byCollection)) return;
		const next = { ...byCollection };
		delete next[collectionId];
		byCollection = next;
		return;
	}
	byCollection = { ...byCollection, [collectionId]: progress };
}

/** Record the latest progress snapshot from the backend's single listener. */
export function recordPipelineProgress(progress: PipelineProgress): void {
	const collectionId = progress.collection_id;
	listenerSnapshots = {
		...listenerSnapshots,
		[collectionId]: pipelineSnapshotCount(collectionId) + 1,
	};
	seedPipelineProgress(collectionId, progress);
}

/** The latest display progress for a collection, when it has work in flight. */
export function pipelineProgressFor(
	collectionId: string,
): PipelineProgress | undefined {
	return byCollection[collectionId];
}
