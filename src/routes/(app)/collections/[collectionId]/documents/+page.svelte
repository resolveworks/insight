<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { open } from '@tauri-apps/plugin-dialog';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import DeletedDocumentRow from '#lib/components/DeletedDocumentRow.svelte';
	import DocumentRow from '#lib/components/DocumentRow.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import ImportFailures from '#lib/components/ImportFailures.svelte';
	import List from '#lib/components/List.svelte';
	import Page from '#lib/components/Page.svelte';
	import PipelineProgress from '#lib/components/PipelineProgress.svelte';
	import {
		processPending,
		restoreDocument,
		retryExtraction,
		startImport,
		trashDocument,
	} from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import { documentName, formatBytes } from '#lib/format.js';
	import { pipelineProgressFor } from '#lib/pipeline.svelte.js';
	import type { DocumentSummary, ImportReport } from '#lib/types/documents.js';
	import type { PageProps } from './$types';
	import type { DocumentsView } from './+page';

	let { data }: PageProps = $props();

	let importReport = $state<ImportReport | null>(null);
	let importError = $state<string | null>(null);
	let actionError = $state<string | null>(null);
	let importing = $state(false);
	let busyDocumentId = $state<string | null>(null);
	let trashingDocument = $state<DocumentSummary | null>(null);

	const collection = $derived(data.collection);
	const collectionId = $derived(data.collection.id);
	const view = $derived(data.view);
	const page = $derived(data.page);
	const total = $derived(data.total);
	const pageCount = $derived(Math.max(1, Math.ceil(total / data.pageSize)));
	const documents = $derived(data.documents);
	const canImport = $derived(collection.name !== null || total > 0);
	const collectionHasDocuments = $derived(collection.document_count > 0);
	const progress = $derived(pipelineProgressFor(collectionId));
	const processing = $derived(progress !== undefined);

	const totalLabel = $derived(
		view === 'active'
			? `${total} active ${total === 1 ? 'document' : 'documents'}`
			: `${total} ${total === 1 ? 'document' : 'documents'} in this collection, including deleted`,
	);

	function go(nextView: DocumentsView, nextPage: number) {
		// The current route with its query replaced; resolve() cannot type a runtime query.
		const href = `${resolve(`collections/${collectionId}/documents`)}?view=${nextView}&page=${nextPage}`;
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		void goto(href);
	}

	async function importDocuments() {
		importReport = null;
		importError = null;
		actionError = null;
		importing = true;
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
			importReport = await startImport(collectionId, paths);
		} catch (e) {
			importError = describeError(e);
		} finally {
			importing = false;
		}
	}

	function requestTrash(document: DocumentSummary) {
		actionError = null;
		trashingDocument = document;
	}

	function confirmTrash() {
		const document = trashingDocument;
		if (!document) return;
		trashingDocument = null;
		void runAction(document, () => trashDocument(collectionId, document.id));
	}

	function restore(document: DocumentSummary) {
		void runAction(document, () => restoreDocument(collectionId, document.id));
	}

	function retry(document: DocumentSummary) {
		void runAction(document, () => retryExtraction(collectionId, document.id));
	}

	function process(document: DocumentSummary) {
		void runAction(document, () => processPending(collectionId, document.id));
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

<Page>
	{#if importError}
		<Alert>{importError}</Alert>
	{/if}

	{#if actionError}
		<Alert>{actionError}</Alert>
	{/if}

	{#if importReport}
		<ImportFailures report={importReport} />
	{/if}

	{#if progress}
		<PipelineProgress {progress} />
	{/if}

	{#if view === 'all' || total > 0 || canImport}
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
				<div class="flex items-center gap-3">
					<span class="text-xs text-neutral-500">
						Up to {formatBytes(data.capabilities.max_original_bytes)} per file
					</span>
					<Button
						variant="solid"
						disabled={importing}
						onclick={importDocuments}
					>
						Import documents
					</Button>
				</div>
			{/if}
		</div>
	{/if}

	{#if total === 0}
		{#if collection.name === null && !processing}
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
		<p class="text-xs text-neutral-500">{totalLabel}</p>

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
					{#if document.membership?.state === 'trashed'}
						<DeletedDocumentRow
							{document}
							busy={busyDocumentId === document.id}
							onRestore={restore}
						/>
					{:else}
						<DocumentRow
							{document}
							href={resolve(
								`collections/${collectionId}/documents/${document.id}`,
							)}
							busy={busyDocumentId === document.id}
							onTrash={requestTrash}
							onRetry={retry}
							onProcess={process}
						/>
					{/if}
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

{#if trashingDocument}
	<ConfirmDialog
		title="Trash document"
		confirmLabel="Trash document"
		message={`Move "${documentName(trashingDocument.id, trashingDocument.name)}" to the trash? Everyone syncing this collection will stop seeing it in the active list and search. You can restore it from All.`}
		onConfirm={confirmTrash}
		onCancel={() => (trashingDocument = null)}
	/>
{/if}
