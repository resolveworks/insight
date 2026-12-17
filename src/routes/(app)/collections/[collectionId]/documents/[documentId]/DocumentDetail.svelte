<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { openDocumentOriginal } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import CollectionNav from '#lib/components/CollectionNav.svelte';
	import DocumentDiagnostics from '#lib/components/DocumentDiagnostics.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ImportActivity from '#lib/components/ImportActivity.svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import { documentName, formatTimestamp } from '#lib/format.js';
	import { isNormalClick } from '#lib/navigation/links.js';
	import CanonicalMarkdown from '#lib/reading/CanonicalMarkdown.svelte';
	import ExtractionPicker from './ExtractionPicker.svelte';
	import MakeMain from './MakeMain.svelte';
	import type { PageData } from './$types';

	interface Props {
		data: PageData;
		collectionId: string;
		documentId: string;
	}

	let { data, collectionId, documentId }: Props = $props();
	const { view } = $derived(data);
	const { document, revision } = $derived(view);
	const extraction = $derived(view.kind === 'read' ? view.extraction : null);
	const nonmain = $derived(
		extraction !== null && extraction.revision !== extraction.current_revision,
	);
	const documentListHref = $derived(page.state.documentListHref);
	const listHref = $derived(resolve(`collections/${collectionId}/documents`));
	const readerHref = $derived(
		resolve(`collections/${collectionId}/documents/${documentId}`),
	);
	const trashed = $derived(
		document?.membership.state === 'trashed' ? document.membership : null,
	);

	let scrollElement = $state<HTMLElement>();
	let openingOriginal = $state(false);
	let originalError = $state<string | null>(null);

	$effect(() => {
		// Reset on revision navigation, not when a mutation refreshes this view.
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
	{#snippet header()}
		<PageHeader
			title={documentName(documentId, document?.name ?? null)}
			back={{
				href: documentListHref ?? listHref,
				label: 'Back to documents',
				onclick: goBack,
			}}
		>
			{#snippet actions()}
				<CollectionNav {collectionId} active="documents" />
			{/snippet}
		</PageHeader>
		<ImportActivity {collectionId} />
	{/snippet}

	{#if document !== null}
		<div class="space-y-3">
			<p class="text-sm wrap-anywhere text-neutral-500">
				Added {formatTimestamp(document.imported_at)} by {document.imported_by}
			</p>
			<div class="flex flex-wrap items-center gap-2">
				{#if data.history !== null}
					<ExtractionPicker
						{collectionId}
						{documentId}
						{readerHref}
						{followDetailLink}
						{extraction}
						history={data.history}
					/>
					{#if extraction && nonmain}
						{#key extraction.revision}
							<MakeMain
								{collectionId}
								{documentId}
								revision={extraction.revision}
							/>
						{/key}
					{/if}
				{:else if extraction && nonmain}
					<span class="text-sm text-neutral-600">
						{formatTimestamp(extraction.created_at)}
					</span>
					{#if extraction.current_revision !== null}
						{@const href = `${readerHref}?${new URLSearchParams({ rev: extraction.current_revision })}`}
						<ButtonLink
							{href}
							variant="outline"
							size="sm"
							onclick={(event) => followDetailLink(event, href)}
						>
							Back to main
						</ButtonLink>
					{/if}
				{/if}
				{#if view.kind !== 'invalid' && (trashed === null || revision !== null)}
					<div class="ml-auto">
						<Button
							variant="ghost"
							size="sm"
							disabled={openingOriginal}
							onclick={openOriginal}
						>
							Open original <Icon name="external-link" />
						</Button>
					</div>
				{/if}
			</div>
			{#if data.history !== null && nonmain}
				<p class="text-xs text-neutral-600">
					Making this version main changes what search and research use.
				</p>
			{/if}
		</div>
	{/if}

	{#if originalError}<Alert>{originalError}</Alert>{/if}
	{#if trashed !== null}
		<Alert variant="warning">
			<p class="font-medium">In trash</p>
			<p>Trashed by {trashed.by} on {formatTimestamp(trashed.at)}.</p>
		</Alert>
	{/if}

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
	{:else if extraction}
		{#key revision}
			{#if extraction.markdown === ''}
				<Alert variant="warning">
					<p class="font-medium">No extractable text</p>
					<p>
						The extractor returned no text for this document. The original is
						still available.
					</p>
				</Alert>
			{:else}
				<CanonicalMarkdown {collectionId} {extraction} />
			{/if}
			<DocumentDiagnostics diagnostics={extraction.diagnostics} />
		{/key}
	{/if}
</Page>
