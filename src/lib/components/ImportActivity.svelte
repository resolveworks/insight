<script lang="ts">
	import {
		importCompleteUntil,
		pipelineProgressFor,
	} from '#lib/pipeline.svelte.js';

	let { collectionId }: { collectionId: string } = $props();
	const activity = $derived(pipelineProgressFor(collectionId)?.import ?? null);
	const completeUntil = $derived(importCompleteUntil(collectionId));
	let now = $state(Date.now());

	const complete = $derived(completeUntil !== null && now < completeUntil);
	const importCount = $derived(activity?.failed_to_import ?? 0);
	const hasFailures = $derived(importCount > 0);
	const milestone = $derived(
		activity?.active
			? 'Importing files.'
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
		? 'shrink-0 border-b border-neutral-200 bg-white px-6 py-2 text-sm text-neutral-800'
		: ''}
>
	{#if activity?.active}
		<div class="flex flex-wrap items-center gap-x-4 gap-y-1">
			<p class="shrink-0 font-medium tabular-nums">
				Importing files · {activity.done.toLocaleString()} of {activity.total.toLocaleString()}
			</p>
			<progress
				aria-label="Files finished"
				value={activity.done}
				max={activity.total}
				class="h-1.5 max-w-48 min-w-12 flex-1 accent-neutral-800"
			></progress>
			<p
				class="min-w-0 flex-1 truncate text-sm text-neutral-600"
				title={activity.reading?.name}
			>
				{#if activity.reading}
					Reading {activity.reading.name} · {activity.reading.pages_read.toLocaleString()}
					{activity.reading.pages_read === 1 ? 'page' : 'pages'} read
				{/if}
			</p>
			<p class="w-full text-xs text-neutral-600 md:w-auto">
				New files may not appear in search yet.
			</p>
		</div>
	{/if}
	<!-- Keep the live region mounted, with milestone text but no ticking counts. -->
	<p role="status" class:sr-only={!complete} class:font-medium={complete}>
		{milestone}
	</p>
	{#if hasFailures}
		<p class="font-medium">
			{importCount.toLocaleString()}
			{importCount === 1 ? 'file' : 'files'} couldn’t be imported
		</p>
	{/if}
</div>
