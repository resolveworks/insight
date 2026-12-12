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
	import {
		createDocumentViewport,
		DOCUMENT_ROW_PITCH,
	} from './document-viewport.svelte.js';

	let { data }: PageProps = $props();

	let scrollElement = $state<HTMLElement>();
	let region = $state<HTMLElement>();
	let entry = $state<HTMLElement>();
	let controls = $state<HTMLElement>();
	let leavingScope: string | undefined;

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
	const scope = $derived(JSON.stringify([collectionId, view, query]));
	const viewport = createDocumentViewport(
		() => ({
			scope,
			collectionId,
			includeTrashed: view === 'all',
			query,
			listing: data.listing,
		}),
		() => ({ scroll: scrollElement, region, controls, entry }),
		() => changingQuery || leavingScope === scope,
	);
	snapshot({
		capture: viewport.capture,
		restore: (position) => void viewport.restore(position),
		reset: viewport.reset,
	});
	const total = $derived(viewport.total);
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

	let navigation: symbol | undefined;

	async function go(nextView: DocumentsView, nextQuery?: string) {
		const filename = nextQuery ?? draftQuery;
		if (nextView !== view || filename !== query) selection.clear();
		viewport.cancel();
		leavingScope = scope;
		const intent = (navigation = Symbol());
		const params = new URLSearchParams({ view: nextView, q: filename });
		// Typing updates the listing without moving focus or adding history entries.
		try {
			await goto(
				resolve(`collections/${collectionId}/documents?${params}`),
				nextQuery === undefined ? undefined : { replace: true, reset: false },
			);
		} finally {
			if (navigation === intent) {
				leavingScope = undefined;
				viewport.resume();
			}
		}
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
	<div bind:this={controls} class="flex flex-col gap-6">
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
					onclick={() => go('active')}
				>
					Active
				</Button>
				<Button
					variant={view === 'all' ? 'solid' : 'outline'}
					size="sm"
					onclick={() => go('all')}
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
					go(view, draftQuery);
				}}
			/>
		</Field>

		<p
			role="status"
			class="text-xs text-neutral-500"
			class:sr-only={total === 0}
		>
			{searching || total > 0 ? totalLabel : ''}
		</p>

		<DocumentBatchControls
			{selection}
			collectionName={collection.name ?? collectionId}
			{total}
			disabled={changingQuery}
		/>
	</div>

	<!-- Scrolling keys work on the list entry and its row controls. -->
	<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
	<section
		bind:this={region}
		aria-label="Document results"
		onkeydown={viewport.onkeydown}
		class="relative [overflow-anchor:none]"
	>
		<!-- The list scrolls from this keyboard entry. Focus the band, not the full scroll height. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div
			bind:this={entry}
			role="group"
			aria-label="Scroll document results"
			aria-describedby={total > 0 ? 'document-scroll-help' : undefined}
			tabindex={total > 0 ? 0 : -1}
			class="pointer-events-none absolute inset-x-0 z-10 rounded-lg focus-visible:focus-ring"
			style:top={`${viewport.visible.start * DOCUMENT_ROW_PITCH}px`}
			style:height={`${total ? (viewport.visible.end - viewport.visible.start) * DOCUMENT_ROW_PITCH : 1}px`}
		></div>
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
						<Button variant="outline" onclick={() => go('all')}>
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
			<p id="document-scroll-help" class="sr-only">
				Use arrow keys or Page Up and Page Down to scroll. Tab to reach visible
				document controls.
			</p>
			<ul
				aria-label="Documents"
				aria-busy={viewport.loading}
				role="list"
				class="document-list relative list-none"
				style:height={`${total * DOCUMENT_ROW_PITCH}px`}
			>
				{#each viewport.rows as document, index (document.id)}
					{@const rank = viewport.start + index}
					<DocumentRow
						{document}
						{collectionId}
						{rank}
						{total}
						style={`top: ${rank * DOCUMENT_ROW_PITCH}px; height: ${DOCUMENT_ROW_PITCH - 8}px`}
						inert={rank < viewport.visible.start ||
							rank >= viewport.visible.end}
						busy={busyDocumentId === document.id}
						onTrash={requestTrash}
						onRestore={restore}
						selected={selection.has(document.id)}
						selectionDisabled={changingQuery || selection.matching}
						onSelect={(selected) => selection.set(document.id, selected)}
					/>
				{/each}
			</ul>
			{#if viewport.error || (viewport.loading && !viewport.hasVisibleRows)}
				<div
					class="absolute inset-x-0 z-10"
					style:top={`${viewport.visible.start * DOCUMENT_ROW_PITCH}px`}
				>
					{#if viewport.error}
						<Alert>
							Couldn’t load documents: {viewport.error}
							{#snippet action()}
								<Button
									variant="outline"
									size="sm"
									onclick={() => {
										entry?.focus({ preventScroll: true });
										viewport.retry();
									}}
								>
									Retry
								</Button>
							{/snippet}
						</Alert>
					{:else}
						<p
							role="status"
							class="rounded-lg bg-neutral-100 p-4 text-sm text-neutral-700"
						>
							Loading documents…
						</p>
					{/if}
				</div>
			{/if}
		{/if}
	</section>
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

<style>
	.document-list > :global(li) {
		position: absolute;
		inset-inline: 0;
		padding-block: 0.5rem;
	}
</style>
