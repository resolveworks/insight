import { listen } from '@tauri-apps/api/event';
import { invalidate } from '$app/navigation';
import { navigating } from '$app/state';
import { mergePipelineProgress } from '#lib/pipeline.svelte.js';
import type { PipelineProgress } from '#lib/types/documents.js';

interface CollectionInvalidated {
	collection_id: string;
}

interface SharingStatusChanged {
	namespace: string | null;
}

/** The data dependencies loads declare and mutations refresh. */
export const dataKeys = {
	collections: 'app:collections',
	sharing: 'app:sharing',
	provider: 'app:provider',
	collection: (collectionId: string): `app:collection:${string}` =>
		`app:collection:${collectionId}`,
	conversations: (collectionId: string): `app:conversations:${string}` =>
		`app:conversations:${collectionId}`,
} as const;

/** Re-read the collection list. */
export async function refreshCollections(): Promise<void> {
	await invalidate(dataKeys.collections);
}

/** Re-read a collection and its document list. */
export async function refreshDocuments(collectionId: string): Promise<void> {
	await invalidate(dataKeys.collection(collectionId));
}

/** Re-read a collection and the collection list. */
export async function refreshCollection(collectionId: string): Promise<void> {
	await Promise.all([refreshCollections(), refreshDocuments(collectionId)]);
}

/** Re-read sharing status for every collection. */
export async function refreshSharing(): Promise<void> {
	await invalidate(dataKeys.sharing);
}

/** Re-read a collection's conversation list. */
export async function refreshConversations(
	collectionId: string,
): Promise<void> {
	await invalidate(dataKeys.conversations(collectionId));
}

/** Re-read the app-global provider configuration. */
export async function refreshProvider(): Promise<void> {
	await invalidate(dataKeys.provider);
}

const pendingPipelineRefreshes = new Set<string>();
let navigationReady = false;

/** Apply pipeline milestones to the committed route, not a route it will replace. */
export function flushPipelineRefreshes(): void {
	navigationReady = true;
	if (pendingPipelineRefreshes.size === 0) return;
	void refreshCollections();
	for (const collectionId of pendingPipelineRefreshes) {
		void refreshDocuments(collectionId);
	}
	pendingPipelineRefreshes.clear();
}

/** Reconcile the layout read with the event stream; either can see a milestone first. */
export function observePipelineProgress(
	progress: PipelineProgress | undefined,
): void {
	// An omitted collection has no revision with which to supersede an event.
	if (!progress) return;
	const change = mergePipelineProgress(progress);
	if (!change) return;

	const previous = change.previous;
	const activity = progress.import;
	const newImport = activity !== null && activity.id !== previous?.import?.id;
	const firstSearchable =
		activity?.searchable && (newImport || !previous?.import?.searchable);
	// Idle can be the only observed snapshot for a short job. Revision merging
	// also ensures the matching layout read/event doesn't refresh again.
	if (firstSearchable || !progress.active) {
		pendingPipelineRefreshes.add(progress.collection_id);
		if (navigationReady && navigating.type === null) flushPipelineRefreshes();
	}
}

let listenersReady: Promise<void> | undefined;

/** Share one subscription between the app shell and initial collection reads. */
export function startInvalidationListeners(): Promise<void> {
	return (listenersReady ??= registerListeners());
}

/** This module is the single consumer of backend invalidation signals. */
async function registerListeners(): Promise<void> {
	await Promise.all([
		listen<CollectionInvalidated>('collection-invalidated', (event) => {
			void refreshCollection(event.payload.collection_id);
		}),
		listen<PipelineProgress>('pipeline-progress', (event) => {
			observePipelineProgress(event.payload);
		}),
		listen<SharingStatusChanged>('sharing-status-changed', () => {
			void refreshSharing();
		}),
	]);
}
