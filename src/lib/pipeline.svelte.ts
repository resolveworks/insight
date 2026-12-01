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

/** Replace one collection's display state; an idle snapshot removes it. */
export function seedPipelineProgress(
	collectionId: string,
	progress: PipelineProgress | undefined,
): void {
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
	seedPipelineProgress(progress.collection_id, progress);
}

/** The latest display progress for a collection, when it has work in flight. */
export function pipelineProgressFor(
	collectionId: string,
): PipelineProgress | undefined {
	return byCollection[collectionId];
}
