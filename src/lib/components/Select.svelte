<script lang="ts">
	import Field from './Field.svelte';

	interface Props {
		options: { value: string; label: string }[];
		value: string;
		label: string;
		hint?: string;
		disabled?: boolean;
		onchange: (value: string) => void;
	}

	let { options, value, label, hint, disabled, onchange }: Props = $props();
</script>

<Field {label} {hint}>
	{#snippet children(field)}
		<select
			{...field}
			{disabled}
			{value}
			onchange={(event) => onchange(event.currentTarget.value)}
			class="w-full cursor-pointer field"
		>
			{#each options as option (option.value)}
				<option value={option.value}>{option.label}</option>
			{/each}
		</select>
	{/snippet}
</Field>
