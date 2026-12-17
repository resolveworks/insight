<script lang="ts">
	import { resolve } from '$app/paths';
	import { collectionDisplayName } from '#lib/api/collection.js';
	import PageHeader from './PageHeader.svelte';
	import CollectionNav, { type Section } from './CollectionNav.svelte';

	interface Props {
		collection: { id: string; name: string | null };
		active: Section;
	}

	let { collection, active }: Props = $props();
</script>

<PageHeader
	title={collectionDisplayName(collection)}
	back={{ href: resolve('collections'), label: 'Back to collections' }}
>
	{#snippet actions()}
		<CollectionNav collectionId={collection.id} {active} />
	{/snippet}
</PageHeader>
