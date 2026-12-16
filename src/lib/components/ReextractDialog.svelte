<script lang="ts">
	import type { Snippet } from 'svelte';
	import { describeError } from '#lib/api/provider.js';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Modal from './Modal.svelte';
	import OcrPreferenceFields from './OcrPreferenceFields.svelte';

	interface Props {
		title: string;
		settings: OcrSettings | Promise<OcrSettings>;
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
</script>

<Modal {title} {onClose}>
	{@render children?.()}
	{#await settings}
		<p class="text-sm text-neutral-600" role="status">Loading OCR settings…</p>
	{:then loaded}
		<p class="text-sm text-neutral-600" role="status">
			{#if pending}
				You can close this dialog while re-extraction runs.
			{:else}
				Changes apply only to this run. Main extractions won’t change.
			{/if}
		</p>
		<OcrPreferenceFields
			settings={loaded}
			preferences={draft ?? loaded.preferences}
			disabled={pending}
			onEdit={(edited) => {
				draft = edited;
				onEdit();
			}}
		/>
		{#if error}<Alert>{error}</Alert>{/if}
	{:catch reason}
		<Alert>Couldn’t load OCR settings: {describeError(reason)}</Alert>
	{/await}
	{#snippet footer(close)}
		<Button variant="outline" onclick={close} autofocus>
			{pending ? 'Close' : 'Cancel'}
		</Button>
		{#await settings then loaded}
			<Button
				variant="solid"
				disabled={pending}
				onclick={() => onConfirm($state.snapshot(draft ?? loaded.preferences))}
			>
				{pending ? 'Re-extracting…' : 'Re-extract'}
			</Button>
		{:catch}
			<!-- Loading errors are shown above. -->
		{/await}
	{/snippet}
</Modal>
