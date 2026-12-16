<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		rows?: number;
		placeholder?: string;
		disabled?: boolean;
		value?: string;
	}

	let {
		label,
		hideLabel,
		hint,
		rows,
		placeholder,
		disabled = false,
		value = $bindable(''),
	}: Props = $props();
</script>

<Field {label} {hideLabel} {hint}>
	{#snippet children(field)}
		<textarea
			{...field}
			{rows}
			{placeholder}
			{disabled}
			bind:value
			class="w-full resize-none field"></textarea>
	{/snippet}
</Field>
