<script lang="ts">
	import type { ImportProgress } from '#lib/types/documents.js';
	import ImportFailures from './ImportFailures.svelte';

	interface Props {
		collectionId: string;
		activity: ImportProgress | null;
		completeUntil: number | null;
		searchReady: boolean;
	}

	let { collectionId, activity, completeUntil, searchReady }: Props = $props();
	let now = $state(Date.now());

	const complete = $derived(completeUntil !== null && now < completeUntil);
	const hasFailures = $derived(
		activity !== null &&
			activity.failed_to_import + activity.failed_to_index > 0,
	);
	const canStartSearching = $derived(
		searchReady && activity?.active && activity.searchable,
	);
	const milestone = $derived(
		activity?.active
			? canStartSearching
				? 'You can start searching now.'
				: 'Importing files.'
			: hasFailures
				? 'Import finished with errors.'
				: complete
					? 'Import complete.'
					: '',
	);

	$effect(() => {
		if (completeUntil === null) return;
		const time = Date.now();
		now = time;
		if (time >= completeUntil) return;
		const timeout = setTimeout(() => (now = Date.now()), completeUntil - time);
		return () => clearTimeout(timeout);
	});
</script>

<div
	class={activity?.active || hasFailures || complete
		? 'shrink-0 border-b border-neutral-200 bg-neutral-50 px-6 py-3 text-sm text-neutral-800'
		: ''}
>
	{#if activity?.active}
		<p class="font-medium">
			Importing files · {activity.done.toLocaleString()} of {activity.total.toLocaleString()}
		</p>
		<progress
			aria-label="Files finished"
			value={activity.done}
			max={activity.total}
			class="my-1.5 block h-2 w-full max-w-xl accent-neutral-800"
		></progress>
	{/if}
	<!-- Keep the live region mounted, with milestone text but no ticking counts. -->
	<p
		role="status"
		class:sr-only={!complete && !canStartSearching}
		class:font-medium={complete}
	>
		{milestone}
	</p>
	{#if activity?.active && activity.reading}
		<p class="text-neutral-600">
			Reading {activity.reading.name} · {activity.reading.pages_read.toLocaleString()}
			{activity.reading.pages_read === 1 ? 'page' : 'pages'} read
		</p>
	{/if}
	{#if activity && hasFailures}
		{#key `${collectionId}:${activity.id}`}
			<ImportFailures {collectionId} {activity} />
		{/key}
	{/if}
</div>
