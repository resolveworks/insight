<script lang="ts">
	import type { Snippet } from 'svelte';
	import ButtonLink from './ButtonLink.svelte';
	import Icon from './Icon.svelte';

	interface Props {
		back?: {
			href: string;
			label: string;
			onclick?: (event: MouseEvent) => void;
		};
		title: string;
		actions?: Snippet;
	}

	let { back, title, actions }: Props = $props();
</script>

<header
	class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-b border-neutral-200 bg-white px-6 py-3"
>
	<div class="flex min-w-0 flex-1 basis-48 items-center gap-2">
		{#if back}
			<ButtonLink
				href={back.href}
				label={back.label}
				onclick={back.onclick}
				variant="ghost"
				size="icon"
			>
				<Icon name="arrow-left" />
			</ButtonLink>
		{/if}
		<h1 class="truncate text-xl font-semibold text-neutral-800" {title}>
			{title}
		</h1>
	</div>
	{#if actions}
		<div class="max-w-full min-w-0">
			{@render actions()}
		</div>
	{/if}
</header>
