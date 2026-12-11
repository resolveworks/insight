<script lang="ts">
	import { selectExtraction } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import { buttonClasses } from '#lib/components/button-classes.js';
	import DocumentDiagnostics from '#lib/components/DocumentDiagnostics.svelte';
	import { formatTimestamp, shortenId } from '#lib/format.js';
	import CanonicalMarkdown from '#lib/reading/CanonicalMarkdown.svelte';
	import type { PageData } from './$types';

	interface Props {
		view: Extract<PageData['view'], { kind: 'read' }>;
		collectionId: string;
		documentId: string;
		readerHref: string;
		active: boolean;
		followDetailLink: (event: MouseEvent, href: string) => void;
	}

	let {
		view,
		collectionId,
		documentId,
		readerHref,
		active,
		followDetailLink,
	}: Props = $props();
	const { extraction, version } = $derived(view);
	const nonmain = $derived(extraction.revision !== extraction.current_revision);
	const mainHref = $derived(
		extraction.current_revision === null
			? null
			: active
				? readerHref
				: `${readerHref}?${new URLSearchParams({ rev: extraction.current_revision })}`,
	);
	const canMakeMain = $derived(
		active && nonmain && version?.available === true && !version.current,
	);
	const createdAt = $derived(version?.created_at ?? null);

	let selecting = $state(false);
	let selectError = $state<string | null>(null);

	async function makeMain() {
		selecting = true;
		selectError = null;
		try {
			await selectExtraction(collectionId, documentId, extraction.revision);
		} catch (error) {
			selectError = `Failed to make extraction main: ${describeError(error)}`;
		} finally {
			selecting = false;
		}
	}
</script>

{#if nonmain}
	<div
		class="rounded-lg border border-neutral-200 px-3 py-2 text-sm text-neutral-700"
	>
		<div class="flex flex-wrap items-center justify-between gap-2">
			<p>
				{#if createdAt !== null}
					Reading extraction from <time datetime={createdAt}>
						{formatTimestamp(createdAt)}
					</time>
				{:else}
					Reading extraction {shortenId(extraction.revision)}
				{/if}
			</p>
			{#if mainHref !== null || canMakeMain}
				<div class="flex flex-wrap gap-2">
					{#if mainHref !== null}
						{@const href = mainHref}
						<!-- eslint-disable svelte/no-navigation-without-resolve -->
						<a
							{href}
							class={buttonClasses('ghost', 'sm')}
							onclick={(event) => followDetailLink(event, href)}
						>
							Back to main
						</a>
						<!-- eslint-enable svelte/no-navigation-without-resolve -->
					{/if}
					{#if canMakeMain}
						<Button
							variant="outline"
							size="sm"
							disabled={selecting}
							onclick={makeMain}
						>
							{selecting ? 'Making main…' : 'Make main'}
						</Button>
					{/if}
				</div>
			{/if}
		</div>
		{#if canMakeMain}
			<p class="mt-1 text-xs text-neutral-600">
				Making this version main changes what search and research use.
			</p>
		{/if}
	</div>
{:else}
	<p class="text-sm text-neutral-500">
		Main extraction{#if createdAt !== null}
			<span aria-hidden="true">·</span>
			<time datetime={createdAt}>{formatTimestamp(createdAt)}</time>
		{/if}
	</p>
{/if}
{#if selectError}<Alert>{selectError}</Alert>{/if}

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
			The extractor returned no text for this document. The original is still
			available.
		</p>
	</Alert>
{:else}
	<CanonicalMarkdown {collectionId} {extraction} />
{/if}
<DocumentDiagnostics diagnostics={extraction.diagnostics} />
