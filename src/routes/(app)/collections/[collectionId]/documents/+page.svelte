<script lang="ts">
	import { goto, snapshot } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { open } from '@tauri-apps/plugin-dialog';
	import { SvelteSet } from 'svelte/reactivity';
	import { untrack } from 'svelte';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import DocumentBatchControls from '#lib/components/DocumentBatchControls.svelte';
	import DocumentRow from '#lib/components/DocumentRow.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Field from '#lib/components/Field.svelte';
	import Page from '#lib/components/Page.svelte';
	import ImportFailures from './ImportFailures.svelte';
	import {
		getImportCapabilities,
		restoreDocument,
		startImport,
		trashDocument,
	} from '#lib/api/document.js';
	import { documentCountLabel } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';
	import { createDocumentSelection } from '#lib/document-selection.svelte.js';
	import { documentName } from '#lib/format.js';
	import {
		isCatalogComplete,
		pipelineProgressFor,
	} from '#lib/pipeline.svelte.js';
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
	const busyRows = new SvelteSet<string>();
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
	const progress = $derived(pipelineProgressFor(collectionId));
	const search = $derived(progress?.search);
	const catalogComplete = $derived(isCatalogComplete(search));
	const hideRows = $derived(
		search?.catalog === 'checking' || search?.catalog === 'unavailable',
	);
	const unnamed = $derived(search?.unnamed ?? 0);
	const catalogNotices = {
		checking: 'Checking the document list…',
		updating: 'Updating the document list… Some documents may not appear yet.',
		incomplete:
			'The document list is incomplete. Some documents may be missing from the list or filename search.',
		unavailable:
			'The document list and filename search are unavailable right now.',
	} as const;
	const catalogNotice = $derived(
		search && search.catalog !== 'ready'
			? catalogNotices[search.catalog]
			: null,
	);

	$effect.pre(() => {
		if (!catalogComplete) untrack(() => selection.cancelMatching());
	});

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
		() => hideRows || changingQuery || leavingScope === scope,
	);
	snapshot({
		capture: viewport.capture,
		restore: (position) => void viewport.restore(position),
		reset: viewport.reset,
	});
	const total = $derived(hideRows ? 0 : viewport.total);
	const canImport = $derived(
		collection.name !== null || collection.document_count > 0 || total > 0,
	);
	const processing = $derived(progress?.active ?? false);

	const totalLabel = $derived(
		searching
			? `${total} matching ${total === 1 ? 'document' : 'documents'}`
			: view === 'active'
				? `${total} active ${total === 1 ? 'document' : 'documents'}`
				: `${total} ${total === 1 ? 'document' : 'documents'}, including those in Trash`,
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
			const { extensions } = await getImportCapabilities();
			const files = await open({
				multiple: true,
				filters: [
					{
						name: 'Supported documents',
						extensions,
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
		void runAction(target, document.id, trashDocument);
	}

	function restore(document: DocumentSummary) {
		void runAction(collectionId, document.id, restoreDocument);
	}

	async function runAction(
		target: string,
		documentId: string,
		action: (collectionId: string, documentId: string) => Promise<void>,
	) {
		const key = `${target}:${documentId}`;
		actionError = null;
		busyRows.add(key);
		try {
			await action(target, documentId);
		} catch (e) {
			actionError = describeError(e);
		} finally {
			busyRows.delete(key);
		}
	}
</script>

<Page bind:scrollElement>
	<div bind:this={controls} class="flex flex-col gap-6">
		{#if data.failures.length > 0}
			{#key `${collectionId}:${progress?.import?.id}`}
				<ImportFailures failures={data.failures} />
			{/key}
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
				disabled={hideRows}
				oninput={(event) => {
					draftQuery = event.currentTarget.value;
					go(view, draftQuery);
				}}
			/>
		</Field>

		{#if catalogNotice || unnamed > 0}
			<Alert variant="warning">
				{#if catalogNotice}<p>{catalogNotice}</p>{/if}
				{#if unnamed > 0}
					<p>
						Waiting for filenames to sync for {documentCountLabel(unnamed)}.
					</p>
				{/if}
			</Alert>
		{/if}

		{#if catalogComplete}
			<p
				role="status"
				class="text-xs text-neutral-500"
				class:sr-only={total === 0}
			>
				{searching || total > 0 ? totalLabel : ''}
			</p>
		{/if}

		<DocumentBatchControls
			{selection}
			collectionName={collection.name ?? collectionId}
			{total}
			disabled={changingQuery || hideRows}
			selectAllDisabled={!catalogComplete}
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
		{#if total === 0 && catalogComplete}
			{#if searching}
				<EmptyState
					title="No matching documents"
					description="Try a different filename or clear the search to browse documents."
				/>
			{:else if collection.name === null && !processing}
				<EmptyState
					title="Waiting for collection data"
					description="If the first sync fails, join again with the same invitation while you’re both online."
				/>
			{:else if processing}
				<EmptyState
					title="Processing documents…"
					description="Documents will appear here as they finish importing."
				/>
			{:else if view === 'active'}
				<EmptyState
					title="No active documents"
					description="Use Add files to import documents. If any documents are in Trash, you can find them under All."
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
		{:else if total > 0}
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
						total={catalogComplete ? total : undefined}
						style={`top: ${rank * DOCUMENT_ROW_PITCH}px; height: ${DOCUMENT_ROW_PITCH - 8}px`}
						inert={rank < viewport.visible.start ||
							rank >= viewport.visible.end}
						busy={busyRows.has(`${collectionId}:${document.id}`)}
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
					style:top={`${viewport.indicatorTop}px`}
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
