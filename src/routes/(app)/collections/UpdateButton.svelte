<script lang="ts">
	import { invoke } from '@tauri-apps/api/core';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import Modal from '#lib/components/Modal.svelte';

	let { version }: { version: string } = $props();
	let open = $state(false);
	let updating = $state(false);
	let error = $state<string | null>(null);

	async function install() {
		updating = true;
		error = null;
		try {
			await invoke('install_update', { version });
		} catch (e) {
			error = `Couldn’t update Insight: ${describeError(e)}`;
			updating = false;
		}
	}
</script>

<Button variant="ghost" size="sm" onclick={() => (open = true)}>
	Update available
</Button>

{#if open}
	<Modal
		title="Update to Insight {version}"
		onClose={updating ? undefined : () => (open = false)}
	>
		{#if updating}
			<p role="status">Updating Insight and restarting…</p>
		{:else}
			<p class="text-sm text-neutral-600">
				Finish any imports or research before updating. Insight will download
				the update and restart.
			</p>
			{#if error}<Alert>{error}</Alert>{/if}
		{/if}
		{#snippet footer(close)}
			{#if !updating}
				<Button variant="outline" onclick={close} autofocus>Later</Button>
				<Button variant="solid" onclick={install}>Update and restart</Button>
			{/if}
		{/snippet}
	</Modal>
{/if}
