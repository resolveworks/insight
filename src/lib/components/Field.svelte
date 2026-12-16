<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		children: Snippet<[{ id: string; 'aria-describedby'?: string }]>;
	}

	let { label, hideLabel, hint, children }: Props = $props();
	const id = $props.id();
	const hintId = $derived(hint ? `${id}-hint` : undefined);
</script>

<div class="flex min-w-0 flex-col gap-2">
	<label
		for={id}
		class="text-sm font-medium text-neutral-800"
		class:sr-only={hideLabel}
	>
		{label}
	</label>
	{@render children({ id, 'aria-describedby': hintId })}
	{#if hint}
		<p id={hintId} class="text-xs text-neutral-600">{hint}</p>
	{/if}
</div>
