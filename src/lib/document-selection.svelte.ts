import { SvelteSet } from 'svelte/reactivity';
import { getMatchingDocumentIds } from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';

/** Selection for one listing scope, independent of which rows are rendered. */
export function createDocumentSelection(
	collectionId: string,
	includeTrashed: boolean,
	query: string,
) {
	const scope = { collectionId, includeTrashed, query: query.trim() } as const;
	let ids = $state.raw(new SvelteSet<string>());
	let matchingRequest = $state<symbol>();
	let error = $state<string | null>(null);

	return {
		scope,
		get count() {
			return ids.size;
		},
		get matching() {
			return matchingRequest !== undefined;
		},
		get error() {
			return error;
		},
		has(id: string) {
			return ids.has(id);
		},
		set(id: string, selected: boolean) {
			if (selected) ids.add(id);
			else ids.delete(id);
		},
		cancelMatching() {
			matchingRequest = undefined;
		},
		clear() {
			matchingRequest = undefined;
			ids.clear();
			error = null;
		},
		snapshot() {
			return { ...scope, documentIds: [...ids] };
		},
		async selectAll() {
			const request = Symbol();
			matchingRequest = request;
			error = null;
			try {
				const matches = await getMatchingDocumentIds(
					collectionId,
					scope.query,
					includeTrashed,
				);
				if (matchingRequest === request) ids = new SvelteSet(matches);
			} catch (e) {
				if (matchingRequest === request) error = describeError(e);
			} finally {
				if (matchingRequest === request) matchingRequest = undefined;
			}
		},
	};
}

/** The reusable selection state for a Documents view. */
export type DocumentSelection = ReturnType<typeof createDocumentSelection>;
