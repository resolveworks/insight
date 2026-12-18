<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { openFileOriginal } from '#lib/api/file.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import CollectionNav from '#lib/components/CollectionNav.svelte';
	import FileDiagnostics from '#lib/components/FileDiagnostics.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ExtractionActivity from '#lib/components/ExtractionActivity.svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import { fileName, formatTimestamp } from '#lib/format.js';
	import { isNormalClick } from '#lib/navigation/links.js';
	import CanonicalMarkdown from '#lib/reading/CanonicalMarkdown.svelte';
	import ExtractionPicker from './ExtractionPicker.svelte';
	import MakeMain from './MakeMain.svelte';
	import type { PageData } from './$types';

	interface Props {
		data: PageData;
		collectionId: string;
		fileId: string;
	}

	let { data, collectionId, fileId }: Props = $props();
	const { view } = $derived(data);
	const { file, revision } = $derived(view);
	const extraction = $derived(view.kind === 'read' ? view.extraction : null);
	const nonmain = $derived(
		extraction !== null && extraction.revision !== extraction.current_revision,
	);
	const fileListHref = $derived(page.state.fileListHref);
	const listHref = $derived(resolve(`collections/${collectionId}/files`));
	const readerHref = $derived(
		resolve(`collections/${collectionId}/files/${fileId}`),
	);
	const trashed = $derived(
		file?.membership.state === 'trashed' ? file.membership : null,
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
		if (fileListHref && isNormalClick(event)) {
			event.preventDefault();
			history.back();
		}
	}

	function followDetailLink(event: MouseEvent, href: string) {
		if (fileListHref && isNormalClick(event)) {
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
			await openFileOriginal(collectionId, fileId, revision);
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
			title={fileName(fileId, file?.name ?? null)}
			back={{
				href: fileListHref ?? listHref,
				label: 'Back to files',
				onclick: goBack,
			}}
		>
			{#snippet actions()}
				<CollectionNav {collectionId} active="files" />
			{/snippet}
		</PageHeader>
		<ExtractionActivity {collectionId} />
	{/snippet}

	{#if file !== null}
		<div class="space-y-3">
			<p class="text-sm wrap-anywhere text-neutral-500">
				Added {formatTimestamp(file.imported_at)}
			</p>
			<div class="flex flex-wrap items-center gap-2">
				{#if data.history !== null}
					<ExtractionPicker
						{collectionId}
						{fileId}
						{readerHref}
						{followDetailLink}
						{extraction}
						history={data.history}
					/>
					{#if extraction && nonmain}
						{#key extraction.revision}
							<MakeMain
								{collectionId}
								{fileId}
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
			<p>Trashed {formatTimestamp(trashed.at)}</p>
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
						The extractor returned no text for this file. The original is still
						available.
					</p>
				</Alert>
			{:else}
				<CanonicalMarkdown {collectionId} {extraction} />
			{/if}
			<FileDiagnostics diagnostics={extraction.diagnostics} />
		{/key}
	{/if}
</Page>
