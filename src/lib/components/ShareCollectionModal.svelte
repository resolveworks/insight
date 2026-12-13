<script lang="ts">
	import Modal from './Modal.svelte';
	import CollectionInvitation from './CollectionInvitation.svelte';
	import { shareCollection } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';

	interface Props {
		collectionId: string;
		onClose: () => void;
	}

	let { collectionId, onClose }: Props = $props();

	let invitation = $state<string | null>(null);
	let error = $state<string | null>(null);
	let copied = $state(false);
	let copyError = $state<string | null>(null);

	const invitationState = $derived(
		error
			? { status: 'error' as const, message: error }
			: invitation
				? { status: 'ready' as const, invitation }
				: { status: 'loading' as const },
	);

	$effect(() => {
		// Closing the modal must not apply this request's result to a newer session.
		let cancelled = false;

		shareCollection(collectionId).then(
			(result) => {
				if (!cancelled) invitation = result;
			},
			(e) => {
				if (cancelled) return;
				console.error('Failed to create invitation:', e);
				error = `Failed to create invitation: ${describeError(e)}`;
			},
		);

		return () => {
			cancelled = true;
		};
	});

	async function copyInvitation() {
		if (!invitation) return;
		try {
			await navigator.clipboard.writeText(invitation);
			copyError = null;
			copied = true;
			setTimeout(() => (copied = false), 2000);
		} catch (e) {
			console.error('Failed to copy invitation:', e);
			copyError =
				"Couldn't copy the invitation. Select it and copy it manually.";
		}
	}
</script>

<Modal title="Share collection" {onClose}>
	<CollectionInvitation
		state={invitationState}
		{copied}
		{copyError}
		onCopy={copyInvitation}
	/>
</Modal>
