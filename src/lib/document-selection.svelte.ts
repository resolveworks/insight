import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import {
	getMatchingDocumentIds,
	trashDocument,
	restoreDocument,
	trashDocuments,
	restoreDocuments,
} from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';
import type {
	DocumentBatchReport,
	DocumentWindow,
} from '#lib/types/documents.js';

// A large move can outlive the listing that started it.
type Move = { action: 'trash' | 'restore' } & (
	| { status: 'running' }
	| { status: 'finished'; report: DocumentBatchReport }
	| { status: 'failed'; error: string }
);
const moves = new SvelteMap<string, Move>();

/** Selection for one listing scope, independent of which rows are rendered. */
export function createDocumentSelection(
	collectionId: string,
	trashed: boolean,
	query: string,
) {
	const scope = { collectionId, trashed, query: query.trim() } as const;
	let ids = $state.raw(new SvelteSet<string>());
	let matchingRequest = $state<symbol>();
	let error = $state<string | null>(null);
	const movingRows = new SvelteSet<string>();
	const move = $derived(moves.get(collectionId));
	const action = trashed ? 'restore' : 'trash';

	function dismissResult() {
		if (move?.status !== 'running') moves.delete(collectionId);
	}

	function retain(matches: string[]) {
		ids = new SvelteSet(matches.filter((id) => ids.has(id)));
	}

	async function match(mode: 'select' | 'retain') {
		const request = Symbol();
		matchingRequest = request;
		error = null;
		try {
			const matches = await getMatchingDocumentIds(
				collectionId,
				scope.query,
				trashed,
			);
			if (matchingRequest !== request) return;
			if (mode === 'select') ids = new SvelteSet(matches);
			else retain(matches);
		} catch (e) {
			if (matchingRequest === request) error = describeError(e);
		} finally {
			if (matchingRequest === request) matchingRequest = undefined;
		}
	}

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
			dismissResult();
			if (selected) ids.add(id);
			else ids.delete(id);
		},
		get moving() {
			return move?.status === 'running'
				? move.action
				: movingRows.size
					? action
					: null;
		},
		busy(id: string) {
			return (
				move?.status === 'running' ||
				movingRows.has(id) ||
				matchingRequest !== undefined
			);
		},
		dismissResult,
		get result() {
			return move?.status === 'finished' ? move : null;
		},
		get moveError() {
			return move?.status === 'failed' ? move.error : null;
		},
		async move(id?: string) {
			const submitted = id === undefined ? [...ids] : [id];
			if (id === undefined)
				moves.set(collectionId, { action, status: 'running' });
			else {
				movingRows.add(id);
				dismissResult();
			}
			try {
				let report: DocumentBatchReport;
				if (id === undefined) {
					const moveBatch = trashed ? restoreDocuments : trashDocuments;
					report = await moveBatch(collectionId, submitted);
				} else {
					const moveRow = trashed ? restoreDocument : trashDocument;
					await moveRow(collectionId, id);
					report = { completed: 1, skipped: 0, failed: 0 };
				}
				// Don't discard selections made while the command was running.
				for (const documentId of submitted) ids.delete(documentId);
				moves.set(collectionId, { action, status: 'finished', report });
			} catch (e) {
				moves.set(collectionId, {
					action,
					status: 'failed',
					error: describeError(e),
				});
			} finally {
				if (id !== undefined) movingRows.delete(id);
			}
		},
		cancelMatching() {
			matchingRequest = undefined;
		},
		clear() {
			dismissResult();
			matchingRequest = undefined;
			ids.clear();
			error = null;
		},
		snapshot() {
			return { ...scope, documentIds: [...ids] };
		},
		async selectAll() {
			dismissResult();
			await match('select');
		},
		reconcile(listing: DocumentWindow) {
			if (!ids.size || matchingRequest || move?.status === 'running') return;
			if (listing.documents.length === listing.total) {
				// A peer may have replaced a selected member without changing the total.
				retain(listing.documents.map(({ id }) => id));
			} else if (ids.size >= listing.total) {
				// Never infer that every result is selected from one window.
				void match('retain');
			}
		},
	};
}

/** The reusable selection state for a Documents view. */
export type DocumentSelection = ReturnType<typeof createDocumentSelection>;
