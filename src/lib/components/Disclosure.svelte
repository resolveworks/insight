<script lang="ts">
	import type { Snippet } from 'svelte';
	import Icon from './Icon.svelte';

	interface Props {
		open?: boolean;
		summary: Snippet;
		children: Snippet;
	}

	let { open, summary, children }: Props = $props();
	// Only a change to the supplied value should override a native toggle.
	const expanded = $derived(open);
</script>

<details open={expanded} class="group">
	<summary
		class="flex cursor-pointer list-none items-center gap-2 py-2 text-sm [&::-webkit-details-marker]:hidden"
	>
		<span class="shrink-0 transition-transform group-open:rotate-90">
			<Icon name="chevron-right" size="sm" />
		</span>
		{@render summary()}
	</summary>
	<div class="ps-6 pt-1 pb-2">{@render children()}</div>
</details>
