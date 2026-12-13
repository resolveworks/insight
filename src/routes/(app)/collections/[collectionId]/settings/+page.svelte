<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import CardSection from '#lib/components/CardSection.svelte';
	import ConfirmDialog from '#lib/components/ConfirmDialog.svelte';
	import Page from '#lib/components/Page.svelte';
	import ShareCollectionModal from '#lib/components/ShareCollectionModal.svelte';
	import SharingStatus from '#lib/components/SharingStatus.svelte';
	import {
		collectionDisplayName,
		removeCollection,
	} from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	const collection = $derived(data.collection);
	const collectionName = $derived(collectionDisplayName(collection));
	const sharing = $derived(data.sharing);

	// Share modal state
	let showShareModal = $state(false);

	// Remove confirmation state
	let confirmingRemoval = $state(false);
	let removeError = $state<string | null>(null);

	async function handleRemoveCollection() {
		confirmingRemoval = false;
		removeError = null;
		try {
			await removeCollection(collection.id);
			await goto(resolve('collections'));
		} catch (e) {
			removeError = `Failed to remove collection: ${describeError(e)}`;
		}
	}
</script>

<Page measure="prose">
	<CardSection
		title="Share"
		description="Share this collection and its documents with others. Collaborators can’t see your conversations."
	>
		<SharingStatus {sharing} />
		{#snippet footer()}
			<Button variant="outline" onclick={() => (showShareModal = true)}>
				Create invitation
			</Button>
		{/snippet}
	</CardSection>

	<CardSection
		title="Remove collection"
		description="Remove this collection from Insight on this device. Stored document data remains on disk."
	>
		{#if removeError}
			<Alert>{removeError}</Alert>
		{/if}
		{#snippet footer()}
			<Button variant="outline" onclick={() => (confirmingRemoval = true)}>
				Remove collection
			</Button>
		{/snippet}
	</CardSection>
</Page>

<!-- Share collection modal -->
{#if showShareModal}
	<ShareCollectionModal
		collectionId={collection.id}
		onClose={() => (showShareModal = false)}
	/>
{/if}

<!-- Remove collection confirmation -->
{#if confirmingRemoval}
	<ConfirmDialog
		title="Remove collection"
		confirmLabel="Remove collection"
		message="Remove &quot;{collectionName}&quot; from Insight? This permanently deletes your local conversations in this collection. Other people’s copies are unaffected."
		onConfirm={handleRemoveCollection}
		onCancel={() => (confirmingRemoval = false)}
	/>
{/if}
