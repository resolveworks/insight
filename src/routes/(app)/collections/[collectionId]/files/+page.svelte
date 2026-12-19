<script lang="ts">
	import { goto, snapshot } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { open } from '@tauri-apps/plugin-dialog';
	import { untrack } from 'svelte';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import TabNav from '#lib/components/TabNav.svelte';
	import FileBatchControls from '#lib/components/FileBatchControls.svelte';
	import FileRow from '#lib/components/FileRow.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Page from '#lib/components/Page.svelte';
	import ImportFailures from './ImportFailures.svelte';
	import { getImportCapabilities, startImport } from '#lib/api/file.js';
	import { fileCountLabel } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';
	import { createFileSelection } from '#lib/file-selection.svelte.js';
	import {
		isCatalogComplete,
		pipelineProgressFor,
	} from '#lib/pipeline.svelte.js';
	import type { PageProps } from './$types';
	import type { FilesView } from './+page';
	import {
		createFileViewport,
		FILE_ROW_PITCH,
	} from './file-viewport.svelte.js';

	let { data }: PageProps = $props();

	let scrollElement = $state<HTMLElement>();
	let region = $state<HTMLElement>();
	let entry = $state<HTMLElement>();
	let searchField: HTMLInputElement;
	let controls = $state<HTMLElement>();
	let leavingScope: string | undefined;

	let pickingFiles = $state(false);
	let importError = $state<string | null>(null);

	const collection = $derived(data.collection);
	const collectionId = $derived(data.collection.id);
	const view = $derived(data.view);
	const trashed = $derived(view === 'trash');
	const query = $derived(data.query);
	let draftQuery = $derived(data.query);
	const selection = $derived(createFileSelection(collectionId, trashed, query));
	const changingQuery = $derived(draftQuery !== query);
	const searchLabel = $derived(trashed ? 'Search Trash' : 'Search files');
	const searching = $derived(query.trim() !== '');
	const progress = $derived(pipelineProgressFor(collectionId));
	const importing = $derived(progress?.import?.active ?? false);
	const search = $derived(progress?.search);
	const catalogComplete = $derived(isCatalogComplete(search));
	const hideRows = $derived(search?.catalog === 'checking');
	const unnamed = $derived(search?.unnamed ?? 0);
	const catalogNotice = $derived(
		hideRows
			? 'Checking the file list…'
			: search?.catalog === 'incomplete'
				? 'The file list may be incomplete or out of date.'
				: null,
	);

	$effect.pre(() => {
		if (!catalogComplete) untrack(() => selection.cancelMatching());
	});

	const scope = $derived(JSON.stringify([collectionId, view, query]));
	const viewport = createFileViewport(
		() => ({
			scope,
			collectionId,
			trashed,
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
	const total = $derived(hideRows ? 0 : viewport.listing.total);
	const catalogVersion = $derived(viewport.listing.version);
	$effect.pre(() => {
		if (!catalogComplete || importing) return;
		// Recheck only on a changed catalog, not on scrolling within it.
		void catalogVersion;
		untrack(() => selection.reconcile(viewport.listing));
	});
	const canImport = $derived(
		collection.name !== null || collection.file_count > 0 || total > 0,
	);
	const processing = $derived(progress?.active ?? false);

	const summary = $derived.by(() => {
		if (importing && (search?.catalog === 'updating' || catalogComplete)) {
			return total > 0 ? `${total} shown` : '';
		}
		if (search?.catalog === 'updating') return 'Updating the file list…';
		if (!catalogComplete || total === 0) return '';
		return searching
			? `${total} matching ${total === 1 ? 'file' : 'files'}`
			: fileCountLabel(total);
	});

	let navigation: symbol | undefined;

	function listingHref(target: FilesView, filename: string) {
		const params = new URLSearchParams({
			...(target === 'trash' && { view: target }),
			...(filename && { q: filename }),
		});
		return resolve(
			`collections/${collectionId}/files${params.size ? `?${params}` : ''}`,
		);
	}

	async function searchFiles(filename: string) {
		draftQuery = filename;
		if (filename !== query) selection.clear();
		viewport.cancel();
		leavingScope = scope;
		const intent = (navigation = Symbol());
		// Typing updates the listing without moving focus or adding history entries.
		try {
			// listingHref resolves the route.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			await goto(listingHref(view, filename), { replace: true, reset: false });
		} finally {
			if (navigation === intent) {
				leavingScope = undefined;
				viewport.resume();
			}
		}
	}

	type ImportSelection = 'files' | 'folders';

	async function pickFiles(kind: ImportSelection) {
		pickingFiles = true;
		try {
			if (kind === 'folders') {
				return await open({ directory: true, multiple: true });
			}
			const { extensions } = await getImportCapabilities();
			return await open({
				multiple: true,
				filters: [
					{
						name: 'Supported files',
						extensions,
					},
				],
			});
		} finally {
			pickingFiles = false;
		}
	}

	async function importFiles(kind: ImportSelection) {
		const target = collectionId;
		importError = null;
		try {
			const paths = await pickFiles(kind);
			if (paths) await startImport(target, paths);
		} catch (e) {
			if (target === collectionId) importError = describeError(e);
		}
	}

	function clearOnEscape(event: KeyboardEvent) {
		if (
			event.key !== 'Escape' ||
			event.defaultPrevented ||
			event.isComposing ||
			!(selection.count || selection.matching)
		)
			return;
		const target = event.target;
		if (
			target instanceof Element &&
			target.closest('dialog, input[type="search"]')
		)
			return;
		selection.clear();
	}
</script>

<svelte:window onkeydown={clearOnEscape} />

<Page compact bind:scrollElement>
	{#snippet header()}
		<div class="flex max-h-[60%] flex-col gap-3 overflow-y-auto px-6 pt-5 pb-1">
			<div class="flex flex-wrap items-center gap-3">
				<div class="relative min-w-0 flex-1 basis-48 sm:max-w-md">
					<span
						class="pointer-events-none absolute inset-y-0 left-3 flex items-center text-neutral-500"
					>
						<Icon name="search" />
					</span>
					<input
						type="search"
						bind:this={searchField}
						aria-label={searchLabel}
						placeholder={searchLabel}
						class="w-full field pl-9"
						value={draftQuery}
						disabled={hideRows}
						oninput={(event) => searchFiles(event.currentTarget.value)}
					/>
				</div>
				<TabNav
					label="File views"
					variant="switch"
					activeId={view}
					items={[
						{
							id: 'files',
							label: 'Files',
							href: listingHref('files', draftQuery),
						},
						{
							id: 'trash',
							label: 'Trash',
							href: listingHref('trash', draftQuery),
						},
					]}
				/>
				{#if !trashed && canImport}
					<div class="ml-auto flex gap-2">
						<Button
							variant="outline"
							disabled={pickingFiles}
							onclick={() => importFiles('folders')}
						>
							<Icon name="plus" /> Add folders
						</Button>
						<Button
							variant="solid"
							disabled={pickingFiles}
							onclick={() => importFiles('files')}
						>
							<Icon name="plus" /> Add files
						</Button>
					</div>
				{/if}
			</div>
			<FileBatchControls
				focusSearch={() => searchField?.focus()}
				{selection}
				{summary}
				collectionName={collection.name ?? collectionId}
				{total}
				disabled={changingQuery || hideRows}
				selectAllDisabled={!catalogComplete || importing}
			/>
		</div>
	{/snippet}
	<div bind:this={controls} class="flex flex-col gap-3 not-has-[>*]:hidden">
		{#if !trashed && data.failures.length > 0}
			{#key `${collectionId}:${progress?.import?.id}`}
				<ImportFailures failures={data.failures} />
			{/key}
		{/if}

		{#if !trashed && importError}
			<Alert>{importError}</Alert>
		{/if}

		{#if catalogNotice || unnamed > 0}
			<Alert variant="warning">
				{#if catalogNotice}<p>{catalogNotice}</p>{/if}
				{#if unnamed > 0}
					<p>
						Waiting for filenames to sync for {fileCountLabel(unnamed)}.
					</p>
				{/if}
			</Alert>
		{/if}
	</div>

	<!-- Scrolling keys work on the list entry and its row controls. -->
	<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
	<section
		bind:this={region}
		aria-label="File results"
		onkeydown={viewport.onkeydown}
		class="relative [overflow-anchor:none]"
	>
		<!-- The list scrolls from this keyboard entry. Focus the band, not the full scroll height. -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<div
			bind:this={entry}
			role="group"
			aria-label="Scroll file results"
			aria-describedby={total > 0 ? 'file-scroll-help' : undefined}
			tabindex={total > 0 ? 0 : -1}
			class="pointer-events-none absolute inset-x-0 z-10 rounded-lg focus-visible:focus-ring"
			style:top={`${viewport.visible.start * FILE_ROW_PITCH}px`}
			style:height={`${total ? (viewport.visible.end - viewport.visible.start) * FILE_ROW_PITCH : 1}px`}
		></div>
		{#if total === 0 && catalogComplete && (!importing || trashed)}
			{#if searching}
				<EmptyState
					title="No matching files"
					description="Try a different search or clear the search box."
				/>
			{:else if collection.name === null && !processing}
				<EmptyState title="Waiting for collection data" />
			{:else if trashed}
				<EmptyState title="Trash is empty" />
			{:else if processing}
				<p role="status" class="text-sm text-neutral-600">Processing files…</p>
			{:else if data.trashOnly}
				<EmptyState title="All files are in Trash" />
			{:else}
				<EmptyState title="No files yet" />
			{/if}
		{:else if total > 0}
			<p id="file-scroll-help" class="sr-only">
				Use arrow keys or Page Up and Page Down to scroll. Tab to reach visible
				file controls.
			</p>
			<ul
				aria-label={trashed ? 'Trash' : 'Files'}
				aria-busy={viewport.loading}
				role="list"
				class="file-list relative list-none"
				style:height={`${total * FILE_ROW_PITCH}px`}
			>
				{#each viewport.rows as file, index (file.id)}
					{@const rank = viewport.start + index}
					<FileRow
						{file}
						{collectionId}
						{rank}
						total={catalogComplete ? total : undefined}
						style={`top: ${rank * FILE_ROW_PITCH}px; height: ${FILE_ROW_PITCH - 8}px`}
						inert={rank < viewport.visible.start ||
							rank >= viewport.visible.end}
						busy={changingQuery || selection.busy(file.id)}
						onMove={() => selection.move(file.id)}
						selected={selection.has(file.id)}
						selectionDisabled={changingQuery || selection.matching}
						onSelect={(selected) => selection.set(file.id, selected)}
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
							Couldn’t load files: {viewport.error}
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
							Loading files…
						</p>
					{/if}
				</div>
			{/if}
		{/if}
	</section>
</Page>

<style>
	.file-list > :global(li) {
		position: absolute;
		inset-inline: 0;
		padding-block: 0.25rem;
	}
</style>
