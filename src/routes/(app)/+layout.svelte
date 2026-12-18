<script lang="ts">
	import { onMount } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import { listenerError } from '../../hooks.client';
	import { checkForUpdate } from '#lib/api/updates.js';
	import { flushRefreshes } from '#lib/invalidation.js';
	import AppShell from '#lib/components/AppShell.svelte';
	import ErrorScreen from '#lib/components/ErrorScreen.svelte';
	import type { LayoutProps } from './$types';

	let { children, data }: LayoutProps = $props();

	onMount(() => {
		if (data.updates?.supported && data.updates.automatic) {
			// Offline startup is normal. Only manual checks surface failures.
			void checkForUpdate().catch(() => {});
		}
	});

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
