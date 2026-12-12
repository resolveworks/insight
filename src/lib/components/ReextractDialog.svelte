<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Modal from './Modal.svelte';
	import OcrPreferenceFields from './OcrPreferenceFields.svelte';

	interface Props {
		title: string;
		settings: OcrSettings;
		pending: boolean;
		error: string | null;
		onEdit: () => void;
		onConfirm: (preferences: OcrPreferences) => void;
		onClose: () => void;
		children?: Snippet;
	}

	let {
		title,
		settings,
		pending,
		error,
		onEdit,
		onConfirm,
		onClose,
		children,
	}: Props = $props();
	let draft = $state.raw<OcrPreferences>();
	const preferences = $derived(draft ?? settings.preferences);
</script>

<Modal {title} {onClose}>
	{@render children?.()}
	<p class="text-sm text-neutral-600" role="status">
		{#if pending}
			You can close this dialog while re-extraction runs.
		{:else}
			These settings start with your saved OCR defaults. Changes apply only to
			this run. Re-extraction won’t replace any main extraction.
		{/if}
	</p>
	<OcrPreferenceFields
		{settings}
		{preferences}
		disabled={pending}
		onEdit={(edited) => {
			draft = edited;
			onEdit();
		}}
	/>
	{#if error}<Alert>{error}</Alert>{/if}
	{#snippet footer()}
		<Button variant="outline" onclick={onClose} autofocus>
			{pending ? 'Close' : 'Cancel'}
		</Button>
		<Button
			variant="solid"
			disabled={pending}
			onclick={() => onConfirm($state.snapshot(preferences))}
		>
			{pending ? 'Re-extracting…' : 'Re-extract'}
		</Button>
	{/snippet}
</Modal>
