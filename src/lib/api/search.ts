import { invoke } from '@tauri-apps/api/core';
import { refreshAllDocuments } from '#lib/invalidation.js';

/** Rebuild the device's search index, then refresh any open collection view. */
export async function rebuildSearchIndex(): Promise<void> {
	try {
		await invoke('rebuild_search_index');
	} finally {
		// A failed rebuild may already have cleared or repopulated part of the catalog.
		await refreshAllDocuments();
	}
}
