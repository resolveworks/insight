<script lang="ts">
	import type { Snippet } from 'svelte';
	import Icon from './Icon.svelte';

	type Variant = 'error' | 'warning';

	interface Props {
		variant?: Variant;
		action?: Snippet;
		children: Snippet;
	}

	let { variant = 'error', action, children }: Props = $props();
</script>

<div
	role={variant === 'error' ? 'alert' : 'status'}
	class="flex items-start gap-2 rounded-lg border p-3 text-sm text-neutral-800 {variant ===
	'error'
		? 'border-red-200 bg-red-50'
		: 'border-neutral-300 bg-neutral-100'}"
>
	{#if variant === 'error'}
		<span class="mt-0.5 shrink-0 text-red-700"><Icon name="warning" /></span>
	{/if}
	<div class="min-w-0 wrap-anywhere">
		{@render children()}
		{#if action}
			<div class="mt-3">
				{@render action()}
			</div>
		{/if}
	</div>
</div>
