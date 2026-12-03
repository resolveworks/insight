<script lang="ts">
	import type { AnswerCitation } from '#lib/types/chat.js';
	import Markdown from './Markdown.svelte';

	type Props = {
		from: 'user' | 'assistant';
		text: string;
		streaming?: boolean;
		citations?: AnswerCitation[];
	};

	let { from, text, streaming = false, citations = [] }: Props = $props();

	// A message is a container, so it takes the container radius while the
	// user surface reuses the solid button token to mean "authored by the user".
	const surface = $derived(
		from === 'user'
			? 'ms-auto w-fit max-w-4/5 rounded-lg bg-neutral-900 px-4 py-3 text-base text-white'
			: 'text-base text-neutral-800',
	);
</script>

<div class={surface}>
	<Markdown content={text} {citations} />
	{#if streaming}
		<span
			class="ms-0.5 inline-block h-4 w-0.5 animate-pulse bg-neutral-800 align-text-bottom"
		></span>
	{/if}
</div>
