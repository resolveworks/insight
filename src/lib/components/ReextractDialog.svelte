<script lang="ts">
	import type { Snippet } from 'svelte';
	import { reextractDocuments } from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import type { OcrPreferences } from '#lib/types/ocr.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Modal from './Modal.svelte';
	import OcrPreferenceFields from './OcrPreferenceFields.svelte';

	interface Props {
		title: string;
		collectionId: string;
		documentIds: string[];
		onClose: () => void;
		onError: (message: string) => void;
		onCreated?: (revision: string) => void;
		children?: Snippet;
	}

	let {
		title,
		collectionId,
		documentIds,
		onClose,
		onError,
		onCreated,
		children,
	}: Props = $props();
	const settings = getOcrSettings();
	let draft = $state.raw<OcrPreferences>();

	async function submit(preferences: OcrPreferences, close: () => void) {
		const request = reextractDocuments(
			collectionId,
			documentIds,
			$state.snapshot(preferences),
		);
		close();
		try {
			const revision = await request;
			if (revision !== null) onCreated?.(revision);
		} catch (error) {
			onError(`Couldn’t re-extract: ${describeError(error)}`);
		}
	}
</script>

<Modal {title} {onClose}>
	{@render children?.()}
	{#await settings}
		<p class="text-sm text-neutral-600" role="status">Loading OCR settings…</p>
	{:then loaded}
		<p class="text-sm text-neutral-600">
			{#if documentIds.length === 1}
				Creates a new extraction without changing the main extraction or your
				saved settings.
			{:else}
				Creates new extractions without changing the main extractions or your
				saved settings.
			{/if}
		</p>
		<OcrPreferenceFields
			settings={loaded}
			preferences={draft ?? loaded.preferences}
			onEdit={(edited) => (draft = edited)}
		/>
	{:catch reason}
		<Alert>Couldn’t load OCR settings: {describeError(reason)}</Alert>
	{/await}
	{#snippet footer(close)}
		<Button variant="outline" onclick={close} autofocus>Cancel</Button>
		{#await settings then loaded}
			<Button
				variant="solid"
				onclick={() => submit(draft ?? loaded.preferences, close)}
			>
				Re-extract
			</Button>
		{:catch}
			<!-- Loading errors are shown above. -->
		{/await}
	{/snippet}
</Modal>
