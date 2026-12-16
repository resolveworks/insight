<script lang="ts">
	import Modal from './Modal.svelte';
	import Button from './Button.svelte';

	interface Props {
		title: string;
		message: string;
		confirmLabel?: string;
		confirmDisabled?: boolean;
		onConfirm: () => void;
		onCancel: () => void;
	}

	let {
		title,
		message,
		confirmLabel = 'Delete',
		confirmDisabled = false,
		onConfirm,
		onCancel,
	}: Props = $props();
</script>

<Modal {title} onClose={onCancel}>
	<p class="text-sm text-neutral-500">{message}</p>
	{#snippet footer(close)}
		<Button variant="outline" onclick={close} autofocus>Cancel</Button>
		<Button variant="solid" disabled={confirmDisabled} onclick={onConfirm}>
			{confirmLabel}
		</Button>
	{/snippet}
</Modal>
