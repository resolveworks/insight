<script lang="ts">
	import DocumentText from './DocumentText.svelte';
	import SectionHeading from './SectionHeading.svelte';
	import { unitLabel } from './document-reader.js';
	import type { Passage } from '#lib/types/documents.js';

	interface Props {
		/** One bounded passage, exactly as the backend sliced it. */
		passage: Passage;
		/** A heading for the passage, when the page shows more than one region. */
		title?: string;
	}

	let { passage, title }: Props = $props();
</script>

<section class="flex flex-col gap-2">
	{#if title}
		<SectionHeading {title} />
	{/if}
	{#if passage.labels.length > 0}
		<div class="flex flex-wrap gap-1.5">
			{#each passage.labels as label, index (index)}
				<span
					class="rounded border border-neutral-200 bg-white px-1.5 py-0.5 text-xs text-neutral-600"
				>
					{unitLabel(passage.unit_kind, label)}
				</span>
			{/each}
		</div>
	{/if}
	<DocumentText segments={passage.segments} />
</section>
