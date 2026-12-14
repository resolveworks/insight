import { listen } from '@tauri-apps/api/event';
import { invalidate } from '$app/navigation';
import { navigating } from '$app/state';
import {
	isCatalogComplete,
	mergePipelineProgress,
} from '#lib/pipeline.svelte.js';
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
	ocr: 'app:ocr',
	collection: (collectionId: string): `app:collection:${string}` =>
		`app:collection:${collectionId}`,
	listing: (collectionId: string): `app:listing:${string}` =>
		`app:listing:${collectionId}`,
	importFailures: (collectionId: string): `app:import-failures:${string}` =>
		`app:import-failures:${collectionId}`,
	conversations: (collectionId: string): `app:conversations:${string}` =>
		`app:conversations:${collectionId}`,
} as const;

async function invalidateData(
	resource: Parameters<typeof invalidate>[0],
): Promise<void> {
	// Kit invalidates the current page, not a destination already loading.
	// A superseded navigation rejects; follow the one that replaced it.
	while (navigating.complete) {
		const navigation = navigating.complete;
		await navigation.catch(() => {});
		if (navigation === navigating.complete) break;
	}
	// Data refreshes should keep navigation context, such as a reader's list origin.
	return invalidate(resource, true);
}

/** Re-read the collection list. */
export async function refreshCollections(): Promise<void> {
	await invalidateData(dataKeys.collections);
}

/** Re-read a collection and its document list. */
export async function refreshDocuments(collectionId: string): Promise<void> {
	await invalidateData(dataKeys.collection(collectionId));
}

/** Re-read a collection and the collection list. */
export async function refreshCollection(collectionId: string): Promise<void> {
	await Promise.all([refreshCollections(), refreshDocuments(collectionId)]);
}

/** Re-read sharing status for every collection. */
export async function refreshSharing(): Promise<void> {
	await invalidateData(dataKeys.sharing);
}

/** Re-read a collection's conversation list. */
export async function refreshConversations(
	collectionId: string,
): Promise<void> {
	await invalidateData(dataKeys.conversations(collectionId));
}

/** Re-read the app-global provider configuration. */
export async function refreshProvider(): Promise<void> {
	await invalidateData(dataKeys.provider);
}

/** Re-read the app-global OCR configuration. */
export async function refreshOcr(): Promise<void> {
	await invalidateData(dataKeys.ocr);
}

const pendingPipelineRefreshes = new Set<string>();
let navigationReady = false;
let refreshing = false;

/** Refresh only the committed page. Coalesce arrivals while refreshes are in flight. */
export async function flushPipelineRefreshes(): Promise<void> {
	navigationReady = true;
	if (refreshing) return;
	refreshing = true;
	try {
		while (pendingPipelineRefreshes.size > 0) {
			const keys = [...pendingPipelineRefreshes];
			pendingPipelineRefreshes.clear();
			await Promise.all(keys.map(invalidateData));
		}
	} finally {
		refreshing = false;
	}
}

/** Reconcile the layout read with the event stream; either can see a milestone first. */
export function observePipelineProgress(
	progress: PipelineProgress | undefined,
): void {
	// An omitted collection has no revision with which to supersede an event.
	if (!progress) return;
	const change = mergePipelineProgress(progress);
	if (!change) return;

	const id = progress.collection_id;
	const catalogCompleted =
		isCatalogComplete(progress.search) &&
		!isCatalogComplete(change.previous?.search);
	if (!progress.active || catalogCompleted) {
		// The filename listing can be complete before text search catches up.
		pendingPipelineRefreshes.add(dataKeys.collections);
		pendingPipelineRefreshes.add(dataKeys.collection(id));
	} else if (
		progress.listing_revision !== (change.previous?.listing_revision ?? 0)
	) {
		// Index commits can change the filename listing while the pipeline is busy.
		pendingPipelineRefreshes.add(dataKeys.listing(id));
	}

	const previousImport = change.previous?.import;
	// Failures append within a period. A new period replaces the list, even
	// if both snapshots report zero: a detail read can see failures between them.
	if (
		progress.import?.id !== previousImport?.id ||
		progress.import?.failed_to_import !== previousImport?.failed_to_import
	) {
		pendingPipelineRefreshes.add(dataKeys.importFailures(id));
	}
	if (navigationReady && pendingPipelineRefreshes.size > 0)
		void flushPipelineRefreshes();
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
