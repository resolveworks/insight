import { listen } from '@tauri-apps/api/event';
import { invalidate } from '$app/navigation';
import { pipelineIsActive } from '#lib/pipeline.js';
import { recordPipelineProgress } from '#lib/pipeline.svelte.js';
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

/**
 * Peer sync is the one change the local process cannot know about, and a
 * collection's pipeline going idle is when extraction has finished changing
 * its documents. Both re-read the collection list and the affected collection.
 *
 * This module is the single consumer of `pipeline-progress` and
 * `collection-invalidated`: progress snapshots update the shared display state,
 * and only an idle snapshot re-reads storage.
 */
export async function startInvalidationListeners(): Promise<void> {
	await listen<CollectionInvalidated>('collection-invalidated', (event) => {
		void refreshCollection(event.payload.collection_id);
	});
	await listen<PipelineProgress>('pipeline-progress', (event) => {
		recordPipelineProgress(event.payload);
		if (!pipelineIsActive(event.payload)) {
			void refreshCollection(event.payload.collection_id);
		}
	});
	await listen<SharingStatusChanged>('sharing-status-changed', () => {
		void refreshSharing();
	});
}
