<script lang="ts">
	import Card from '#lib/components/Card.svelte';
	import {
		collectionDisplayName,
		fileCountLabel,
	} from '#lib/api/collection.js';
	import { pipelineProgressFor } from '#lib/pipeline.svelte.js';
	import type { Collection } from '#lib/types/files.js';

	interface Props {
		collection: Collection;
		href: string;
	}

	let { collection, href }: Props = $props();
	const status = $derived.by(() => {
		if (collection.name === null) return 'Waiting for first sync';
		const progress = pipelineProgressFor(collection.id);
		if (progress?.import?.active) return 'Importing files…';
		if (progress?.reextraction?.active) return 'Re-extracting files…';
		const search = progress?.search;
		switch (search?.catalog) {
			case 'checking':
				return 'Checking the file list…';
			case 'updating':
				return 'Updating the file list…';
			case 'incomplete':
				return 'The file list may be incomplete or out of date.';
		}
		if (search?.unnamed)
			return `Waiting for filenames to sync for ${fileCountLabel(search.unnamed)}.`;
		return fileCountLabel(collection.file_count);
	});
</script>

<Card {href} padding="sm">
	<h3 class="text-sm font-semibold text-neutral-800">
		{collectionDisplayName(collection)}
	</h3>
	<p class="mt-1 text-sm text-neutral-500">{status}</p>
</Card>
