<script lang="ts">
	import { page } from '$app/state';
	import { untrack } from 'svelte';
	import CollectionHeader from '#lib/components/CollectionHeader.svelte';
	import type { Section } from '#lib/components/CollectionNav.svelte';
	import ExtractionActivity from '#lib/components/ExtractionActivity.svelte';
	import { observePipelineProgress } from '#lib/invalidation.js';
	import type { LayoutProps } from './$types';

	let { data, children }: LayoutProps = $props();

	$effect.pre(() => {
		const progress = data.progress;
		untrack(() => observePipelineProgress(progress));
	});

	const documentRoute =
		'/(app)/collections/[collectionId]/documents/[documentId]';
	const sectionByRoute: Record<string, Section> = {
		'/(app)/collections/[collectionId]/research': 'research',
		'/(app)/collections/[collectionId]/documents': 'documents',
		[documentRoute]: 'documents',
		'/(app)/collections/[collectionId]/settings': 'settings',
	};

	const active = $derived.by((): Section => {
		const section = sectionByRoute[page.route.id ?? ''];
		if (section === undefined) {
			throw new Error(`Unknown collection route: ${page.route.id}`);
		}
		return section;
	});
</script>

{#if page.route.id === documentRoute && !page.error}
	{@render children()}
{:else}
	<div class="flex h-full flex-col">
		<CollectionHeader collection={data.collection} {active} />
		<ExtractionActivity collectionId={data.collection.id} />
		<div class="min-h-0 flex-1">
			{@render children()}
		</div>
	</div>
{/if}
