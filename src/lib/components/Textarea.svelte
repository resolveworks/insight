<script lang="ts">
	import type { HTMLTextareaAttributes } from 'svelte/elements';
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		rows?: number;
		autoGrow?: boolean;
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
			class="w-full resize-none field {autoGrow
				? 'field-sizing-content max-h-[min(10rem,30vh)]'
				: ''}"></textarea>
	{/snippet}
</Field>
