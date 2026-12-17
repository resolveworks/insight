<script module lang="ts">
	export type Section = 'research' | 'documents' | 'settings';
</script>

<script lang="ts">
	import { resolve } from '$app/paths';
	import TabNav from './TabNav.svelte';

	let { collectionId, active }: { collectionId: string; active: Section } =
		$props();

	const sections = $derived(
		[
			{ id: 'research', label: 'Research' },
			{ id: 'documents', label: 'Documents' },
			{ id: 'settings', label: 'Settings' },
		].map((section) => ({
			...section,
			href: resolve(`collections/${collectionId}/${section.id}`),
		})),
	);
</script>

<TabNav label="Collection sections" items={sections} activeId={active} />
