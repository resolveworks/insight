<script lang="ts">
	import {
		activityCompleteUntil,
		pipelineProgressFor,
		type ActivityKind,
	} from '#lib/pipeline.svelte.js';

	let { collectionId }: { collectionId: string } = $props();
	const progress = $derived(pipelineProgressFor(collectionId));
	const kinds: ActivityKind[] = ['import', 'reextraction'];
	let now = $state(Date.now());

	$effect(() => {
		const time = Date.now();
		now = time;
		const timers = kinds.map((kind) => {
			const until = activityCompleteUntil(collectionId, kind);
			if (until !== null && until > time) {
				return setTimeout(() => (now = Date.now()), until - time);
			}
		});
		return () => timers.forEach(clearTimeout);
	});
</script>

{#each kinds as kind (kind)}
	{@const activity = progress?.[kind]}
	{@const importing = kind === 'import'}
	{@const label = importing ? 'Importing files' : 'Re-extracting documents'}
	{@const title = importing ? 'Import' : 'Re-extraction'}
	{@const complete = now < (activityCompleteUntil(collectionId, kind) ?? 0)}
	{@const issues = activity && (activity.failed > 0 || activity.skipped > 0)}
	<div
		class={activity?.active || issues || complete
			? 'shrink-0 border-b border-neutral-200 bg-white px-6 py-2 text-sm text-neutral-800'
			: ''}
	>
		{#if activity?.active}
			<div class="flex flex-wrap items-center gap-x-4 gap-y-1">
				<p class="shrink-0 font-medium tabular-nums">
					{label} · {activity.done.toLocaleString()} of {activity.total.toLocaleString()}
				</p>
				<progress
					aria-label={importing ? 'Files finished' : 'Documents finished'}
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
				{#if importing}
					<p class="w-full text-xs text-neutral-600 md:w-auto">
						New files may not appear in search yet.
					</p>
				{/if}
			</div>
		{/if}
		<!-- Announce milestones, not ticking file and page counts. -->
		<div aria-live="polite">
			{#if activity}
				<p role="status" class:sr-only={!complete} class:font-medium={complete}>
					{#if activity.active}
						{label}.
					{:else if activity.failed}
						{title} finished with errors.
					{:else if activity.skipped}
						{title} finished with skipped documents.
					{:else if complete}
						{title} complete.
					{/if}
				</p>
			{/if}
		</div>
		{#if activity && issues}
			{#if importing}
				<p class="font-medium">
					{activity.failed.toLocaleString()}
					{activity.failed === 1 ? 'file' : 'files'} couldn’t be imported
				</p>
			{:else if !activity.active}
				{@const { done, skipped, failed } = activity}
				{@const results = [
					`${done - skipped - failed} completed`,
					skipped && `${skipped} skipped`,
					failed && `${failed} failed`,
				]
					.filter(Boolean)
					.join(', ')}
				<p class="font-medium wrap-anywhere">
					Re-extraction: {results}. {activity.first_error ?? ''}
				</p>
			{/if}
		{/if}
	</div>
{/each}
