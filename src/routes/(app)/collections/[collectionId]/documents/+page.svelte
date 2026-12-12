<script lang="ts">
	import { goto, snapshot } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { open } from '@tauri-apps/plugin-dialog';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import DocumentBatchControls from '#lib/components/DocumentBatchControls.svelte';
	import DocumentRow from '#lib/components/DocumentRow.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Field from '#lib/components/Field.svelte';
	import List from '#lib/components/List.svelte';
	import Page from '#lib/components/Page.svelte';
	import {
		restoreDocument,
		startImport,
		trashDocument,
	} from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import { createDocumentSelection } from '#lib/document-selection.svelte.js';
	import { documentName } from '#lib/format.js';
	import { pipelineProgressFor } from '#lib/pipeline.svelte.js';
	import type { DocumentSummary } from '#lib/types/documents.js';
	import type { PageProps } from './$types';
	import type { DocumentsView } from './+page';

	let { data }: PageProps = $props();

	let scrollElement = $state<HTMLElement>();
	snapshot({
		capture: () => scrollElement?.scrollTop ?? 0,
		restore: (scrollTop) => {
			if (scrollElement) scrollElement.scrollTop = scrollTop;
		},
		reset: () => {
			if (scrollElement) scrollElement.scrollTop = 0;
		},
	});

	let importError = $state<string | null>(null);
	let actionError = $state<string | null>(null);
	let busyDocumentId = $state<string | null>(null);
	let trashing = $state.raw<{
		collectionId: string;
		document: DocumentSummary;
	} | null>(null);

	const collection = $derived(data.collection);
	const collectionId = $derived(data.collection.id);
	const view = $derived(data.view);
	const query = $derived(data.query);
	let draftQuery = $derived(data.query);
	const selection = $derived(
		createDocumentSelection(collectionId, view === 'all', query),
	);
	const changingQuery = $derived(draftQuery !== query);
	const searching = $derived(query.trim() !== '');
	const page = $derived(data.page);
	const total = $derived(data.total);
	const pageCount = $derived(Math.max(1, Math.ceil(total / data.pageSize)));
	const documents = $derived(data.documents);
	const collectionHasDocuments = $derived(collection.document_count > 0);
	const canImport = $derived(
		collection.name !== null || collectionHasDocuments || total > 0,
	);
	const processing = $derived(
		pipelineProgressFor(collectionId)?.active ?? false,
	);

	const totalLabel = $derived(
		searching
			? `${total} matching ${total === 1 ? 'document' : 'documents'}`
			: view === 'active'
				? `${total} active ${total === 1 ? 'document' : 'documents'}`
				: `${total} ${total === 1 ? 'document' : 'documents'} in this collection, including deleted`,
	);

	function go(nextView: DocumentsView, nextPage: number, nextQuery?: string) {
		if (nextView !== view || (nextQuery ?? draftQuery) !== query)
			selection.clear();
		const params = new URLSearchParams({
			view: nextView,
			page: String(nextPage),
			q: nextQuery ?? draftQuery,
		});
		// Typing updates the listing without moving focus or adding history entries.
		void goto(
			resolve(`collections/${collectionId}/documents?${params}`),
			nextQuery === undefined ? undefined : { replace: true, reset: false },
		);
	}

	async function importDocuments() {
		const target = collectionId;
		importError = null;
		actionError = null;
		try {
			const files = await open({
				multiple: true,
				filters: [
					{
						name: 'Supported documents',
						extensions: data.capabilities.extensions,
					},
				],
			});
			if (!files) return;
			const paths = Array.isArray(files) ? files : [files];
			await startImport(target, paths);
		} catch (e) {
			if (target === collectionId) importError = describeError(e);
		}
	}

	function requestTrash(document: DocumentSummary) {
		actionError = null;
		trashing = { collectionId, document };
	}

	function confirmTrash() {
		if (!trashing) return;
		const { document, collectionId: target } = trashing;
		trashing = null;
		void runAction(document, () => trashDocument(target, document.id));
	}

	function restore(document: DocumentSummary) {
		void runAction(document, () => restoreDocument(collectionId, document.id));
	}

	async function runAction(
		document: DocumentSummary,
		action: () => Promise<void>,
	) {
		actionError = null;
		busyDocumentId = document.id;
		try {
			await action();
		} catch (e) {
			actionError = describeError(e);
		} finally {
			if (busyDocumentId === document.id) busyDocumentId = null;
		}
	}
</script>

<Page bind:scrollElement>
	{#if data.failures.length > 0}
		<section
			class="rounded-lg border border-neutral-300 bg-neutral-100 p-4 text-sm text-neutral-800"
		>
			<h2 id="import-failures" class="font-medium">Import failures</h2>
			<ul
				aria-labelledby="import-failures"
				class="mt-2 list-disc space-y-1 ps-4 break-words"
			>
				{#each data.failures as failure, index (index)}
					<li>
						{failure.path}: {failure.message}
					</li>
				{/each}
			</ul>
		</section>
	{/if}

	{#if importError}
		<Alert>{importError}</Alert>
	{/if}

	{#if actionError}
		<Alert>{actionError}</Alert>
	{/if}

	<div class="flex flex-wrap items-center justify-between gap-3">
		<div
			class="flex items-center gap-2"
			role="group"
			aria-label="Document filter"
		>
			<Button
				variant={view === 'active' ? 'solid' : 'outline'}
				size="sm"
				onclick={() => go('active', 1)}
			>
				Active
			</Button>
			<Button
				variant={view === 'all' ? 'solid' : 'outline'}
				size="sm"
				onclick={() => go('all', 1)}
			>
				All
			</Button>
		</div>
		{#if canImport}
			<Button variant="solid" onclick={importDocuments}>Add files</Button>
		{/if}
	</div>

	<Field id="filename-search" label="Search by filename">
		<input
			id="filename-search"
			type="search"
			class="w-full max-w-md field"
			value={draftQuery}
			oninput={(event) => {
				draftQuery = event.currentTarget.value;
				go(view, 1, draftQuery);
			}}
		/>
	</Field>

	<p role="status" class="text-xs text-neutral-500" class:sr-only={total === 0}>
		{searching || total > 0 ? totalLabel : ''}
	</p>

	<DocumentBatchControls
		{selection}
		collectionName={collection.name ?? collectionId}
		{total}
		disabled={changingQuery}
	/>

	{#if total === 0}
		{#if searching}
			<EmptyState
				title="No matching documents"
				description="Try a different filename or clear the search to browse documents."
			/>
		{:else if collection.name === null && !processing}
			<EmptyState
				title="Waiting for collection data"
				description="Documents will appear here after a peer syncs this collection."
			/>
		{:else if processing}
			<EmptyState
				title="Processing documents…"
				description="Documents will appear here as they finish importing."
			/>
		{:else if view === 'active' && collectionHasDocuments}
			<EmptyState
				title="No active documents"
				description="Nothing is active in this collection right now. Documents in the trash appear under All."
			>
				{#snippet action()}
					<Button variant="outline" onclick={() => go('all', 1)}>
						View all documents
					</Button>
				{/snippet}
			</EmptyState>
		{:else}
			<EmptyState
				title="No documents yet"
				description="Documents you import or that arrive from colleagues syncing this collection will appear here as they become available."
			/>
		{/if}
	{:else}
		{#if documents.length === 0}
			<EmptyState
				title="No documents on this page"
				description="The listing has fewer pages than this address asks for."
			>
				{#snippet action()}
					<Button variant="outline" onclick={() => go(view, 1)}>
						Go to first page
					</Button>
				{/snippet}
			</EmptyState>
		{:else}
			<List>
				{#each documents as document (document.id)}
					<DocumentRow
						{document}
						{collectionId}
						busy={busyDocumentId === document.id}
						onTrash={requestTrash}
						onRestore={restore}
						selected={selection.has(document.id)}
						selectionDisabled={changingQuery || selection.matching}
						onSelect={(selected) => selection.set(document.id, selected)}
					/>
				{/each}
			</List>
		{/if}

		{#if pageCount > 1}
			<nav
				class="flex items-center justify-between gap-3"
				aria-label="Document pages"
			>
				<Button
					variant="outline"
					size="sm"
					disabled={page <= 1}
					onclick={() => go(view, page - 1)}
				>
					Previous
				</Button>
				<span class="text-xs text-neutral-500">
					Page {page} of {pageCount}
				</span>
				<Button
					variant="outline"
					size="sm"
					disabled={page >= pageCount}
					onclick={() => go(view, page + 1)}
				>
					Next
				</Button>
			</nav>
		{/if}
	{/if}
</Page>

{#if trashing}
	{@const { document } = trashing}
	<ConfirmDialog
		title="Trash document"
		confirmLabel="Trash document"
		message={`Move "${documentName(document.id, document.name)}" to the trash? Everyone syncing this collection will stop seeing it in the active list and search. You can restore it from All.`}
		onConfirm={confirmTrash}
		onCancel={() => (trashing = null)}
	/>
{/if}
