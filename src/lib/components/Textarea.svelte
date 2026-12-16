<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		rows?: number;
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
			{placeholder}
			autofocus={autofocus || undefined}
			{readonly}
			{disabled}
			bind:value
			class="w-full resize-none field"></textarea>
	{/snippet}
</Field>
