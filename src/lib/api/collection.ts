import { invoke } from '@tauri-apps/api/core';
import { refreshCollections, refreshSharing } from '#lib/invalidation.js';
import { forgetCollection } from '#lib/stores/conversations.svelte.js';
import type { Collection } from '#lib/types/documents.js';
import type { CollectionSharingStatus } from '#lib/types/sharing.js';

/** List every collection. */
export async function listCollections(): Promise<Collection[]> {
	return invoke<Collection[]>('get_collections');
}

/** Create a collection and re-read the collection list. */
export async function createCollection(name: string): Promise<Collection> {
	const collection = await invoke<Collection>('create_collection', { name });
	await refreshCollections();
	return collection;
}

/** Remove a collection from this device and re-read the collection list. */
export async function removeCollection(collectionId: string): Promise<void> {
	await invoke('remove_collection', { collectionId });
	forgetCollection(collectionId);
	await refreshCollections();
}

/** Create an invitation that grants read and write access to a collection. */
export async function shareCollection(collectionId: string): Promise<string> {
	const invitation = await invoke<string>('share_collection', { collectionId });
	await refreshSharing();
	return invitation;
}

/** Read a collection's current sharing status. */
export async function getCollectionSharingStatus(
	collectionId: string,
): Promise<CollectionSharingStatus> {
	return invoke<CollectionSharingStatus>('get_collection_sharing_status', {
		collectionId,
	});
}

/** Join a shared collection and re-read the collection list. */
export async function joinCollection(invitation: string): Promise<string> {
	const collectionId = await invoke<string>('join_collection', {
		invitation: invitation.trim(),
	});
	await refreshCollections();
	return collectionId;
}

/** A collection's display name, pending metadata included. */
export function collectionDisplayName(
	collection: Pick<Collection, 'id' | 'name'>,
): string {
	return collection.name ?? `Shared collection ${collection.id.slice(0, 8)}`;
}

/** A collection's document count with its unit, e.g. "1 document". */
export function documentCountLabel(count: number): string {
	return `${count} ${count === 1 ? 'document' : 'documents'}`;
}
