<script lang="ts">
	import type { Snippet } from 'svelte';
	import Icon from './Icon.svelte';

	interface Props {
		variant?: 'row' | 'inline';
		summary: Snippet;
		children: Snippet;
	}

	let { variant = 'row', summary, children }: Props = $props();
</script>

<details class="group">
	<summary
		class="flex cursor-pointer list-none items-center rounded-sm py-1 text-sm hover:text-neutral-950 focus-visible:focus-ring {variant ===
		'inline'
			? 'w-fit gap-1 font-medium text-neutral-600'
			: 'gap-2 text-neutral-700 hover:bg-neutral-100'} [&::-webkit-details-marker]:hidden"
	>
		<span
			class="shrink-0 text-neutral-500 transition-transform group-open:rotate-90"
			class:order-last={variant === 'inline'}
		>
			<Icon name="chevron-right" size="sm" />
		</span>
		{@render summary()}
	</summary>
	<div class="pt-1 pb-2" class:ps-6={variant === 'row'}>
		{@render children()}
	</div>
</details>
