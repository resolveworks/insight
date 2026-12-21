<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		label: string;
		hideLabel?: boolean;
		hint?: string;
		type?: 'text' | 'password' | 'url';
		placeholder?: string;
		required?: boolean;
		oninput?: (value: string) => void;
		autofocus?: boolean;
		readonly?: boolean;
		disabled?: boolean;
		value?: string;
	}

	let {
		label,
		hideLabel,
		hint,
		type = 'text',
		placeholder,
		required,
		oninput,
		autofocus = false,
		readonly = false,
		disabled = false,
		value = $bindable(''),
	}: Props = $props();
</script>

<Field {label} {hideLabel} {hint}>
	{#snippet children(field)}
		<!-- svelte-ignore a11y_autofocus -->
		<input
			{...field}
			{type}
			{placeholder}
			{required}
			oninput={(event) => oninput?.(event.currentTarget.value)}
			autofocus={autofocus || undefined}
			{readonly}
			{disabled}
			bind:value
			class="w-full field"
		/>
	{/snippet}
</Field>
