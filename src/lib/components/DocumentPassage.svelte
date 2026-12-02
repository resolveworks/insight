<script lang="ts">
	import DocumentText from './DocumentText.svelte';
	import SectionHeading from './SectionHeading.svelte';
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
	<DocumentText segments={passage.segments} />
</section>
