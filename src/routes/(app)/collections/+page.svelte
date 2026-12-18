<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { untrack } from 'svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import CollectionModal from '#lib/components/CollectionModal.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import CardGrid from '#lib/components/CardGrid.svelte';
	import CollectionCard from '#lib/components/CollectionCard.svelte';
	import { observePipelineProgress } from '#lib/invalidation.js';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	$effect.pre(() => {
		const progress = data.progress;
		untrack(() => progress.forEach(observePipelineProgress));
	});

	let dialog = $state<'create' | 'join' | null>(null);
	let invitation = $state('');
</script>

{#snippet collectionActions()}
	<div class="flex flex-wrap items-center justify-center gap-2">
		<Button variant="outline" onclick={() => (dialog = 'join')}>
			Join collection
		</Button>
		<Button variant="solid" onclick={() => (dialog = 'create')}>
			<Icon name="plus" /> Create collection
		</Button>
	</div>
{/snippet}

<Page compact>
	{#snippet header()}
		<PageHeader title="Collections">
			{#snippet actions()}
				<div class="flex items-center gap-2">
					{#if data.updates?.available}
						<ButtonLink
							href="{resolve('settings')}#updates"
							variant="ghost"
							size="sm"
						>
							Update available
						</ButtonLink>
					{/if}
					<ButtonLink href={resolve('settings')} variant="outline" size="sm">
						Settings
					</ButtonLink>
				</div>
			{/snippet}
		</PageHeader>
	{/snippet}

	{#if data.collections.length === 0}
		<EmptyState title="No collections yet" action={collectionActions} />
	{:else}
		<div class="self-end">{@render collectionActions()}</div>
		<CardGrid>
			{#each data.collections as collection (collection.id)}
				<CollectionCard
					{collection}
					href={resolve(`collections/${collection.id}`)}
				/>
			{/each}
		</CardGrid>
	{/if}
</Page>

{#if dialog}
	<CollectionModal
		action={dialog}
		bind:invitation
		onClose={() => (dialog = null)}
		onComplete={(collectionId) => {
			dialog = null;
			goto(resolve(`collections/${collectionId}/files`));
		}}
	/>
{/if}
