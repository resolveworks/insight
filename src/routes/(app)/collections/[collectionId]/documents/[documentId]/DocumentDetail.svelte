<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { openDocumentOriginal } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import TabNav from '#lib/components/TabNav.svelte';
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
	const { view } = $derived(data);
	const document = $derived(
		view.kind === 'read' ? view.extraction.document : view.document,
	);
	const documentListHref = $derived(page.state.documentListHref);
	const listHref = $derived(resolve(`collections/${collectionId}/documents`));
	const readerHref = $derived(
		resolve(`collections/${collectionId}/documents/${documentId}`),
	);
	const active = $derived(document?.membership.state === 'active');
	const trashed = $derived(
		document?.membership.state === 'trashed' ? document.membership : null,
	);
	const onExtractions = $derived(view.kind === 'extractions');
	const revision = $derived(
		view.kind === 'read' || view.kind === 'problem' ? view.revision : null,
	);
	const tabs = $derived([
		{
			id: 'read',
			label: 'Read',
			href:
				revision === null
					? readerHref
					: `${readerHref}?${new URLSearchParams({ rev: revision })}`,
		},
		{
			id: 'extractions',
			label: 'Extractions',
			href: `${readerHref}?tab=extractions`,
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
		<div class="flex items-start gap-2">
			<ButtonLink
				href={documentListHref ?? listHref}
				label="Back to documents"
				variant="ghost"
				size="icon"
				onclick={goBack}
			>
				<Icon name="arrow-left" />
			</ButtonLink>
			<div class="min-w-0 flex-1">
				<h2 class="text-xl font-semibold wrap-break-word text-neutral-800">
					{documentName(documentId, document?.name ?? null)}
				</h2>
				{#if document !== null}
					<div
						class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm wrap-anywhere text-neutral-500"
					>
						<span>Added {formatTimestamp(document.imported_at)}</span>
						<span aria-hidden="true">·</span>
						<span>{document.imported_by}</span>
					</div>
				{/if}
			</div>
			{#if document !== null && view.kind !== 'invalid' && (trashed === null || revision !== null)}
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
			<div class="mt-3 border-b border-neutral-200">
				<TabNav
					label="Document views"
					items={tabs}
					activeId={onExtractions ? 'extractions' : 'read'}
					onNavigate={followDetailLink}
				/>
			</div>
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
				{followDetailLink}
				{view}
			/>
		{/key}
	{/if}
</Page>
