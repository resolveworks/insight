<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { openDocumentOriginal } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import { buttonClasses } from '#lib/components/button-classes.js';
	import DocumentDiagnostics from '#lib/components/DocumentDiagnostics.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Page from '#lib/components/Page.svelte';
	import { formatTimestamp } from '#lib/format.js';
	import {
		isNormalClick,
		sourceOrigin,
	} from '#lib/navigation/source-origin.js';
	import CanonicalMarkdown from './CanonicalMarkdown.svelte';
	import ExtractionHistory from './ExtractionHistory.svelte';
	import type { PageProps } from './$types';

	let { data, params }: PageProps = $props();
	const { collectionId, documentId } = $derived(params);
	const { summary, request, extraction, problem, extractionHistory } =
		$derived(data);
	const origin = $derived(sourceOrigin(page.state));
	const listHref = $derived(resolve(`collections/${collectionId}/documents`));
	const readerHref = $derived(
		resolve(`collections/${collectionId}/documents/${documentId}`),
	);
	const trashed = $derived(
		summary?.membership?.state === 'trashed' ? summary.membership : null,
	);
	const noncurrent = $derived(
		request.kind === 'read' &&
			request.revision !== null &&
			extraction !== null &&
			request.revision !== extraction.current_revision,
	);
	const cited = $derived(
		request.kind === 'read' &&
			(request.ranges.length > 0 || /^#figure-\d+$/.test(page.url.hash)),
	);
	const currentHref = $derived(
		extraction?.current_revision == null
			? null
			: `${readerHref}?${new URLSearchParams({ rev: extraction.current_revision })}`,
	);

	let openingOriginal = $state(false);
	let originalError = $state<string | null>(null);

	function goBack(event: MouseEvent) {
		if (origin && isNormalClick(event)) {
			event.preventDefault();
			history.back();
		}
	}

	function viewCurrent(event: MouseEvent) {
		if (currentHref && isNormalClick(event)) {
			event.preventDefault();
			// The replacement must carry the origin that belongs to this history entry.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			void goto(currentHref, { replace: true, state: page.state });
		}
	}

	async function openOriginal() {
		if (request.kind !== 'read') return;
		openingOriginal = true;
		originalError = null;
		try {
			await openDocumentOriginal(collectionId, documentId, request.revision);
		} catch (error) {
			originalError = `Failed to open original: ${describeError(error)}`;
		} finally {
			openingOriginal = false;
		}
	}
</script>

{#key readerHref + page.url.search + page.url.hash}
	<Page measure="prose">
		<div>
			<div class="mb-2 flex flex-wrap items-center gap-2">
				<!-- Contextual origin paths are already resolved. -->
				<!-- eslint-disable svelte/no-navigation-without-resolve -->
				<a
					href={origin?.href ?? listHref}
					class={buttonClasses('outline', 'sm')}
					onclick={goBack}
				>
					<Icon name="arrow-left" size="sm" />
					{origin?.label ?? 'Back to documents'}
				</a>
				<!-- eslint-enable svelte/no-navigation-without-resolve -->
				{#if summary !== null && request.kind === 'read' && (trashed === null || request.revision !== null)}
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
			<h2 class="text-xl font-semibold wrap-break-word text-neutral-800">
				{extraction?.name ?? summary?.name ?? documentId}
			</h2>
			{#if summary !== null}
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

		{#if originalError}<Alert>{originalError}</Alert>{/if}

		{#if noncurrent}
			<Alert variant="warning">
				<span>{cited ? 'Cited extraction' : 'Noncurrent extraction'}</span>
				{#if currentHref}
					<span aria-hidden="true"> · </span>
					<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -->
					<a href={currentHref} class="underline" onclick={viewCurrent}>
						View current
					</a>
				{/if}
			</Alert>
		{/if}
		{#if trashed !== null}
			<Alert variant="warning">
				<p class="font-medium">In trash</p>
				<p>Trashed by {trashed.by} on {formatTimestamp(trashed.at)}.</p>
			</Alert>
		{/if}

		{#if extractionHistory !== null}
			<!-- The reader URL key also scopes pending actions and errors to this view. -->
			<ExtractionHistory
				{collectionId}
				{documentId}
				history={extractionHistory}
			/>
		{/if}

		{#if request.kind === 'invalid'}
			<Alert>
				<p class="font-medium">Invalid source link</p>
				<p>{request.message}</p>
			</Alert>
		{:else if problem}
			<Alert variant="warning">
				<p class="font-medium">{problem.title}</p>
				<p>{problem.message}</p>
			</Alert>
		{:else if extraction}
			{#if extraction.partially_indexed}
				<Alert variant="warning">
					<p class="font-medium">Search covers only part of this document</p>
					<p>The full extraction is shown here.</p>
				</Alert>
			{/if}
			{#if extraction.markdown === ''}
				<Alert variant="warning">
					<p class="font-medium">No extractable text</p>
					<p>
						The extractor returned no text for this document. The original is
						still available.
					</p>
				</Alert>
			{:else}
				<CanonicalMarkdown
					{collectionId}
					{extraction}
					ranges={request.ranges}
					fragment={page.url.hash}
				/>
			{/if}
			<DocumentDiagnostics diagnostics={extraction.diagnostics} />
		{/if}
	</Page>
{/key}
