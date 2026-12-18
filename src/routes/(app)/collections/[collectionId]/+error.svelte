<script lang="ts">
	import { page } from '$app/state';
	import { refreshFiles } from '#lib/invalidation.js';
	import ErrorScreen from '#lib/components/ErrorScreen.svelte';

	const collectionId = $derived(page.params.collectionId!);

	async function retry() {
		await refreshFiles(collectionId);
	}
</script>

<ErrorScreen
	notFound={page.status === 404}
	message="Failed to load files: {page.error?.message}"
	onRetry={retry}
/>
