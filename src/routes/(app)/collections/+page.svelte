<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { untrack } from 'svelte';
	import Alert from '#lib/components/Alert.svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import JoinCollectionModal from '#lib/components/JoinCollectionModal.svelte';
	import NewCollectionForm from '#lib/components/NewCollectionForm.svelte';
	import CardGrid from '#lib/components/CardGrid.svelte';
	import CollectionCard from '#lib/components/CollectionCard.svelte';
	import { createCollection } from '#lib/api/collection.js';
	import { describeError } from '#lib/api/provider.js';
	import { observePipelineProgress } from '#lib/invalidation.js';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	$effect.pre(() => {
		const progress = data.progress;
		untrack(() => progress.forEach(observePipelineProgress));
	});

	// Join modal state
	let showJoinModal = $state(false);
	let invitation = $state('');

	const collectionList = $derived(data.collections);
	let createError = $state<string | null>(null);

	async function handleCreateCollection(name: string) {
		createError = null;
		try {
			const collection = await createCollection(name);
			goto(resolve(`collections/${collection.id}`));
		} catch (e) {
			createError = `Failed to create collection: ${describeError(e)}`;
		}
	}
</script>

{#snippet collectionActions()}
	<div class="flex flex-wrap items-center gap-2">
		<NewCollectionForm onCreate={handleCreateCollection} />
		<Button variant="outline" onclick={() => (showJoinModal = true)}>
			Join collection
		</Button>
	</div>
{/snippet}

<Page compact>
	{#snippet header()}
		<PageHeader title="Collections">
			{#snippet actions()}
				<ButtonLink href={resolve('settings')} variant="outline" size="sm">
					Settings
				</ButtonLink>
			{/snippet}
		</PageHeader>
	{/snippet}

	{#if createError}
		<Alert>{createError}</Alert>
	{/if}

	<!-- Collections grid -->
	{#if collectionList.length === 0}
		<EmptyState title="No collections yet" action={collectionActions} />
	{:else}
		{@render collectionActions()}
		<CardGrid>
			{#each collectionList as collection (collection.id)}
				<CollectionCard
					{collection}
					href={resolve(`collections/${collection.id}`)}
				/>
			{/each}
		</CardGrid>
	{/if}
</Page>

<!-- Join collection modal -->
{#if showJoinModal}
	<JoinCollectionModal
		bind:invitation
		onClose={() => (showJoinModal = false)}
		onJoined={(collectionId) => {
			showJoinModal = false;
			goto(resolve(`collections/${collectionId}/documents`));
		}}
	/>
{/if}
