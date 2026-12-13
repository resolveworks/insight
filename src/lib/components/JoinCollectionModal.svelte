<script lang="ts">
	import { onMount } from 'svelte';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Modal from './Modal.svelte';
	import Textarea from './Textarea.svelte';
	import { joinCollection } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';

	interface Props {
		invitation?: string;
		onClose: () => void;
		onJoined: (collectionId: string) => void;
	}

	let { invitation = $bindable(''), onClose, onJoined }: Props = $props();

	let joining = $state(false);
	let error = $state<string | null>(null);
	// Ignore a join that finishes after this modal has closed.
	let cancelled = false;

	onMount(() => {
		return () => {
			cancelled = true;
		};
	});

	async function handleJoinCollection() {
		if (!invitation.trim()) return;

		joining = true;
		error = null;

		try {
			const collectionId = await joinCollection(invitation);
			if (cancelled) return;
			invitation = '';
			onJoined(collectionId);
		} catch (e) {
			if (cancelled) return;
			console.error('Failed to join collection:', e);
			error = `Failed to join collection: ${describeError(e)}`;
		} finally {
			if (!cancelled) joining = false;
		}
	}
</script>

<Modal title="Join collection" {onClose}>
	<Textarea
		placeholder="Paste invitation here..."
		bind:value={invitation}
		rows={3}
		hint="Both of you must be online for the first sync. If it fails, use the same invitation again."
	/>
	{#if error}
		<Alert>{error}</Alert>
	{/if}
	{#snippet footer()}
		<Button variant="outline" onclick={onClose}>Cancel</Button>
		<Button
			variant="solid"
			onclick={handleJoinCollection}
			disabled={joining || !invitation.trim()}
		>
			{joining ? 'Joining...' : 'Join collection'}
		</Button>
	{/snippet}
</Modal>
