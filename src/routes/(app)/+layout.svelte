<script lang="ts">
	import { onMount } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import {
		flushPipelineRefreshes,
		startInvalidationListeners,
	} from '#lib/invalidation.js';
	import AppShell from '#lib/components/AppShell.svelte';

	let { children } = $props();

	afterNavigate(flushPipelineRefreshes);

	onMount(() => {
		void startInvalidationListeners();
	});
</script>

<AppShell>
	{@render children()}
</AppShell>
