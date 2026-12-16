<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		type?: 'text' | 'password';
		placeholder?: string;
		disabled?: boolean;
		value?: string;
	}

	let {
		label,
		hideLabel,
		hint,
		type = 'text',
		placeholder,
		disabled = false,
		value = $bindable(''),
	}: Props = $props();
</script>

<Field {label} {hideLabel} {hint}>
	{#snippet children(field)}
		<input
			{...field}
			{type}
			{placeholder}
			{disabled}
			bind:value
			class="w-full field"
		/>
	{/snippet}
</Field>
