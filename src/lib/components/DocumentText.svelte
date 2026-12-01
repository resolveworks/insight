<script lang="ts">
	import Card from './Card.svelte';
	import type { TextSegment } from '#lib/types/documents.js';

	interface Props {
		/**
		 * The runs of text the backend sliced for display, in order. Each run's
		 * `text` is shown verbatim: the reader never indexes this text by byte or
		 * by code point.
		 */
		segments: TextSegment[];
	}

	let { segments }: Props = $props();

	let highlighted = $state<HTMLElement | null>(null);

	$effect(() => {
		const mark = highlighted;
		if (mark) mark.scrollIntoView({ block: 'center' });
	});
</script>

<Card>
	<pre
		class="font-sans text-base leading-relaxed whitespace-pre-wrap text-neutral-800">{#each segments as segment, index (index)}{#if segment.highlight}<mark
					bind:this={highlighted}
					data-highlight="true"
					class="rounded-sm bg-yellow-300 px-0.5 text-neutral-900 ring-2 ring-neutral-800"
					>{segment.text}</mark
				>{:else}{segment.text}{/if}{/each}</pre>
</Card>
