<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { HTMLTextareaAttributes } from 'svelte/elements';
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		rows?: number;
		autoGrow?: boolean;
		action?: Snippet;
		element?: HTMLTextAreaElement;
		onkeydown?: HTMLTextareaAttributes['onkeydown'];
		placeholder?: string;
		autofocus?: boolean;
		readonly?: boolean;
		disabled?: boolean;
		value?: string;
	}

	let {
		label,
		hideLabel,
		hint,
		rows,
		autoGrow = false,
		action,
		element = $bindable(),
		onkeydown,
		placeholder,
		autofocus = false,
		readonly = false,
		disabled = false,
		value = $bindable(''),
	}: Props = $props();
</script>

<Field {label} {hideLabel} {hint}>
	{#snippet children(field)}
		<div
			class={action
				? 'flex items-end gap-2 field py-0 ps-0 has-[textarea:focus]:focus-ring'
				: ''}
		>
			<!-- svelte-ignore a11y_autofocus -->
			<textarea
				{...field}
				{rows}
				{onkeydown}
				bind:this={element}
				{placeholder}
				autofocus={autofocus || undefined}
				{readonly}
				{disabled}
				bind:value
				class="block w-full resize-none {action
					? 'min-w-0 py-4 ps-4 text-base placeholder-neutral-500 focus:outline-none'
					: 'field'} {autoGrow
					? 'field-sizing-content max-h-[min(10rem,30vh)]'
					: ''}"></textarea>
			{#if action}
				<div class="mb-3 flex shrink-0">{@render action()}</div>
			{/if}
		</div>
	{/snippet}
</Field>
