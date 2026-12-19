<script lang="ts">
	import type { AnswerCitation } from '#lib/types/chat.js';
	import Markdown from './Markdown.svelte';

	type Props = {
		from: 'user' | 'assistant';
		text: string;
		streaming?: boolean;
		citations?: AnswerCitation[];
		citationOffset?: number;
	};

	let {
		from,
		text,
		streaming = false,
		citations = [],
		citationOffset = 0,
	}: Props = $props();

	const surface = $derived(
		from === 'user'
			? 'ms-auto w-fit max-w-4/5 rounded-lg bg-neutral-200/70 px-4 py-2.5'
			: 'leading-relaxed',
	);
</script>

<div class="text-base text-neutral-800 {surface}">
	<Markdown content={text} {citations} {citationOffset} />
	{#if streaming}
		<span
			class="ms-0.5 inline-block h-4 w-0.5 animate-pulse bg-neutral-800 align-text-bottom"
		></span>
	{/if}
</div>
