<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { openDocumentOriginal } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import { buttonClasses } from '#lib/components/button-classes.js';
	import Icon from '#lib/components/Icon.svelte';
	import Page from '#lib/components/Page.svelte';
	import { documentName, formatTimestamp } from '#lib/format.js';
	import { isNormalClick } from '#lib/navigation/links.js';
	import DocumentRead from './DocumentRead.svelte';
	import ExtractionHistory from './ExtractionHistory.svelte';
	import type { PageData } from './$types';

	interface Props {
		data: PageData;
		collectionId: string;
		documentId: string;
	}

	let { data, collectionId, documentId }: Props = $props();
	const { summary, view } = $derived(data);
	const documentListHref = $derived(page.state.documentListHref);
	const listHref = $derived(resolve(`collections/${collectionId}/documents`));
	const readerHref = $derived(
		resolve(`collections/${collectionId}/documents/${documentId}`),
	);
	const active = $derived(summary?.membership?.state === 'active');
	const trashed = $derived(
		summary?.membership?.state === 'trashed' ? summary.membership : null,
	);
	const onExtractions = $derived(view.kind === 'extractions');
	const revision = $derived(
		view.kind === 'read' || view.kind === 'problem' ? view.revision : null,
	);
	const tabs = $derived([
		{
			label: 'Read',
			href:
				revision === null
					? readerHref
					: `${readerHref}?${new URLSearchParams({ rev: revision })}`,
			current: !onExtractions,
		},
		{
			label: 'Extractions',
			href: `${readerHref}?tab=extractions`,
			current: onExtractions,
		},
	]);

	let scrollElement = $state<HTMLElement>();
	let openingOriginal = $state(false);
	let originalError = $state<string | null>(null);

	$effect(() => {
		// Reset on tab/revision navigation, not when a mutation refreshes this view.
		void onExtractions;
		void revision;
		if (scrollElement) scrollElement.scrollTop = 0;
	});

	function goBack(event: MouseEvent) {
		if (documentListHref && isNormalClick(event)) {
			event.preventDefault();
			history.back();
		}
	}

	function followDetailLink(event: MouseEvent, href: string) {
		if (documentListHref && isNormalClick(event)) {
			event.preventDefault();
			// Keep the list and its scroll snapshot immediately behind this detail view.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			void goto(href, { replace: true, state: page.state });
		}
	}

	async function openOriginal() {
		openingOriginal = true;
		originalError = null;
		try {
			await openDocumentOriginal(collectionId, documentId, revision);
		} catch (error) {
			originalError = `Failed to open original: ${describeError(error)}`;
		} finally {
			openingOriginal = false;
		}
	}
</script>

<Page measure="prose" bind:scrollElement>
	<header>
		<!-- Contextual origin paths are already resolved. -->
		<!-- eslint-disable svelte/no-navigation-without-resolve -->
		<a
			href={documentListHref ?? listHref}
			class={buttonClasses('ghost', 'sm')}
			onclick={goBack}
		>
			<Icon name="arrow-left" size="sm" />
			Back to documents
		</a>
		<!-- eslint-enable svelte/no-navigation-without-resolve -->
		<div class="mt-3 flex flex-wrap items-start justify-between gap-3">
			<div class="min-w-0">
				<h2 class="text-xl font-semibold wrap-break-word text-neutral-800">
					{documentName(documentId, summary?.name ?? null)}
				</h2>
				{#if summary !== null && (summary.imported_at !== null || summary.imported_by !== null)}
					<div
						class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-neutral-500"
					>
						{#if summary.imported_at !== null}
							<span>Added {formatTimestamp(summary.imported_at)}</span>
						{/if}
						{#if summary.imported_by !== null}
							{#if summary.imported_at !== null}<span aria-hidden="true">
									·
								</span>{/if}
							<span>{summary.imported_by}</span>
						{/if}
					</div>
				{/if}
			</div>
			{#if summary !== null && view.kind !== 'invalid' && (trashed === null || revision !== null)}
				<Button
					variant="outline"
					size="sm"
					disabled={openingOriginal}
					onclick={openOriginal}
				>
					Open original
				</Button>
			{/if}
		</div>

		{#if active}
			<!-- Like TabNav, these are links; list-origin navigation carries history state. -->
			<nav
				aria-label="Document views"
				class="mt-4 flex gap-1 border-b border-neutral-200"
			>
				{#each tabs as tab (tab.label)}
					<!-- eslint-disable svelte/no-navigation-without-resolve -->
					<a
						href={tab.href}
						class="rounded-t-md border-b-2 px-4 py-2 text-sm font-medium transition-colors focus-visible:focus-ring {tab.current
							? 'border-neutral-800 text-neutral-800'
							: 'border-transparent text-neutral-500 hover:text-neutral-800'}"
						aria-current={tab.current ? 'page' : undefined}
						onclick={(event) => followDetailLink(event, tab.href)}
					>
						{tab.label}
					</a>
					<!-- eslint-enable svelte/no-navigation-without-resolve -->
				{/each}
			</nav>
		{/if}
	</header>

	{#if originalError}<Alert>{originalError}</Alert>{/if}
	{#if trashed !== null}
		<Alert variant="warning">
			<p class="font-medium">In trash</p>
			<p>Trashed by {trashed.by} on {formatTimestamp(trashed.at)}.</p>
		</Alert>
	{/if}

	<ExtractionHistory
		{collectionId}
		{documentId}
		{readerHref}
		{followDetailLink}
		view={view.kind === 'extractions' ? view : null}
	/>
	{#if view.kind === 'invalid'}
		<Alert>
			<p class="font-medium">Invalid extraction link</p>
			<p>Use one nonempty extraction revision.</p>
		</Alert>
	{:else if view.kind === 'problem'}
		<Alert variant="warning">
			<p class="font-medium">{view.problem.title}</p>
			<p>{view.problem.message}</p>
		</Alert>
	{:else if view.kind === 'read'}
		{#key view.revision}
			<DocumentRead
				{collectionId}
				{documentId}
				{readerHref}
				{active}
				{followDetailLink}
				{view}
			/>
		{/key}
	{/if}
</Page>
