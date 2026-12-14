<script lang="ts">
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import LoadingSpinner from '#lib/components/LoadingSpinner.svelte';
	import CanonicalMarkdown from '#lib/reading/CanonicalMarkdown.svelte';
	import type { PageData } from './$types';

	interface Props {
		collectionId: string;
		content: NonNullable<PageData['source']>['content'];
		onclose: () => void;
		scrollContainer?: HTMLDivElement;
	}

	let {
		collectionId,
		content,
		onclose,
		scrollContainer = $bindable(),
	}: Props = $props();
	let figureError = $state<{ content: Props['content']; message: string }>();
</script>

<aside
	aria-label="Source preview"
	class="flex w-[46%] min-w-0 flex-col border-s border-neutral-200 bg-white"
>
	<header
		class="flex shrink-0 items-center justify-between gap-2 border-b border-neutral-200 px-3 py-2"
	>
		<div class="min-w-0">
			<h2 class="text-xs font-medium text-neutral-500">Source preview</h2>
			{#await content then source}
				{#if source.kind === 'extraction'}
					<p
						class="truncate text-sm font-medium text-neutral-800"
						title={source.extraction.document.name}
					>
						{source.extraction.document.name}
					</p>
				{/if}
			{/await}
		</div>
		<Button
			variant="ghost"
			size="icon"
			label="Close source preview"
			onclick={onclose}
		>
			<Icon name="close" />
		</Button>
	</header>
	{#if figureError?.content === content}
		<Alert>{figureError.message}</Alert>
	{/if}
	<!-- svelte-ignore a11y_no_noninteractive_tabindex (keyboard-scrollable viewport) -->
	<div
		bind:this={scrollContainer}
		role="region"
		aria-label="Source content"
		tabindex="0"
		class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 py-4 [overflow-anchor:none] focus-visible:focus-ring"
	>
		{#await content}
			<LoadingSpinner ariaLabel="Loading source" />
		{:then source}
			{#if source.kind === 'error'}
				<Alert>{source.message}</Alert>
			{:else if scrollContainer}
				<CanonicalMarkdown
					{collectionId}
					extraction={source.extraction}
					ranges={source.ranges}
					figure={source.figure}
					{scrollContainer}
					onFigureError={(message) => (figureError = { content, message })}
				/>
			{/if}
		{/await}
	</div>
</aside>
