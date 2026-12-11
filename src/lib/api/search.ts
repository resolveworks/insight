import { invoke } from '@tauri-apps/api/core';
import { refreshAllDocuments } from '#lib/invalidation.js';

/** Rebuild the device's search index, then refresh any open collection view. */
export async function rebuildSearchIndex(): Promise<void> {
	await invoke('rebuild_search_index');
	await refreshAllDocuments();
}
