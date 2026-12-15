<script lang="ts">
	import { afterNavigate } from '$app/navigation';
	import { listenerError } from '../../hooks.client';
	import { flushRefreshes } from '#lib/invalidation.js';
	import AppShell from '#lib/components/AppShell.svelte';
	import ErrorScreen from '#lib/components/ErrorScreen.svelte';

	let { children } = $props();

	if (listenerError === null) afterNavigate(flushRefreshes);
</script>

<AppShell>
	{#if listenerError !== null}
		<ErrorScreen
			message="Could not start live updates: {listenerError}"
			onRetry={() => location.reload()}
		/>
	{:else}
		{@render children()}
	{/if}
</AppShell>
