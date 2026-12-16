<script lang="ts">
	import { onDestroy } from 'svelte';
	import { createCollection, joinCollection } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Input from './Input.svelte';
	import Modal from './Modal.svelte';
	import Textarea from './Textarea.svelte';

	interface Props {
		action: 'create' | 'join';
		invitation: string;
		onClose: () => void;
		onComplete: (collectionId: string) => void;
	}

	let {
		action,
		invitation = $bindable(),
		onClose,
		onComplete,
	}: Props = $props();
	let name = $state('');
	let pending = $state(false);
	let error = $state<string | null>(null);
	const creating = $derived(action === 'create');
	const title = $derived(creating ? 'Create collection' : 'Join collection');
	const canSubmit = $derived(
		!pending && !!(creating ? name : invitation).trim(),
	);

	// Closing the dialog doesn't cancel a command already sent to storage.
	let closed = false;
	onDestroy(() => {
		closed = true;
	});

	async function submit(event: SubmitEvent) {
		event.preventDefault();
		if (!canSubmit) return;
		pending = true;
		error = null;
		try {
			const id = creating
				? (await createCollection(name.trim())).id
				: await joinCollection(invitation);
			if (closed) return;
			if (!creating) invitation = '';
			onComplete(id);
		} catch (e) {
			error = `Failed to ${action} collection: ${describeError(e)}`;
			pending = false;
		}
	}
</script>

<form onsubmit={submit}>
	<Modal {title} {onClose}>
		{#if creating}
			<Input
				label="Collection name"
				bind:value={name}
				autofocus
				readonly={pending}
			/>
		{:else}
			<Textarea
				label="Invitation"
				hideLabel
				placeholder="Paste invitation here…"
				bind:value={invitation}
				autofocus
				readonly={pending}
				rows={3}
				hint="Both of you must be online for the first sync. If it fails, use the same invitation again."
			/>
		{/if}
		{#if error}<Alert>{error}</Alert>{/if}
		{#snippet footer(close)}
			<Button variant="outline" onclick={close}>
				{pending ? 'Close' : 'Cancel'}
			</Button>
			<Button variant="solid" type="submit" disabled={!canSubmit}>
				{pending ? (creating ? 'Creating…' : 'Joining…') : title}
			</Button>
		{/snippet}
	</Modal>
</form>
