<script lang="ts">
	import Card from '#lib/components/Card.svelte';
	import {
		collectionDisplayName,
		documentCountLabel,
	} from '#lib/api/collection.js';
	import {
		isCatalogComplete,
		pipelineProgressFor,
	} from '#lib/pipeline.svelte.js';
	import type { Collection } from '#lib/types/documents.js';

	interface Props {
		collection: Collection;
		href: string;
	}

	let { collection, href }: Props = $props();
	const progress = $derived(pipelineProgressFor(collection.id));
</script>

<Card {href} padding="sm">
	<h3 class="text-sm font-semibold text-neutral-800">
		{collectionDisplayName(collection)}
	</h3>
	{#if collection.name === null}
		<p class="mt-1 text-sm text-neutral-500">Waiting for first sync</p>
	{:else if progress?.import?.active}
		<p class="mt-1 text-sm text-neutral-500">Importing files…</p>
	{:else if progress?.reextraction?.active}
		<p class="mt-1 text-sm text-neutral-500">Re-extracting documents…</p>
	{:else if isCatalogComplete(progress?.search)}
		<p class="mt-1 text-sm text-neutral-500">
			{documentCountLabel(collection.document_count)}
		</p>
	{/if}
</Card>
