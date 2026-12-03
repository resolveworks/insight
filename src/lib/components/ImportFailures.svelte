<script lang="ts">
	import { getImportFailures } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import type { ImportFailure, ImportProgress } from '#lib/types/documents.js';
	import Button from './Button.svelte';

	interface Props {
		collectionId: string;
		activity: ImportProgress;
	}

	let { collectionId, activity }: Props = $props();
	let expanded = $state(false);
	let attempt = $state(0);
	let result = $state<{ failures: ImportFailure[] } | { error: string } | null>(
		null,
	);

	const importId = $derived(activity.id);
	const active = $derived(activity.active);
	const importCount = $derived(activity.failed_to_import);
	const indexCount = $derived(activity.failed_to_index);

	$effect(() => {
		if (!expanded) return;
		// While open, fetch the final list on completion, or fetch on request.
		// Don't transfer a growing list in response to every failure counter tick.
		void active;
		void attempt;
		let current = true;
		result = null;
		void getImportFailures(collectionId, importId).then(
			(failures) => {
				if (current) result = { failures };
			},
			(error) => {
				if (current) result = { error: describeError(error) };
			},
		);
		return () => {
			current = false;
		};
	});
</script>

<details bind:open={expanded}>
	<summary class="cursor-pointer py-1 font-medium">
		{#if importCount > 0}
			{importCount.toLocaleString()}
			{importCount === 1 ? 'file' : 'files'} couldn’t be imported
		{/if}
		{#if importCount > 0 && indexCount > 0}
			·
		{/if}
		{#if indexCount > 0}
			{indexCount.toLocaleString()}
			{indexCount === 1 ? 'file was' : 'files were'} imported but couldn’t be indexed
			for search
		{/if}
	</summary>
	{#if expanded}
		<div class="max-h-40 overflow-auto py-1 ps-4">
			{#if !result}
				<p>Loading failure details…</p>
			{:else if 'error' in result}
				<p role="alert">Couldn’t load failure details: {result.error}</p>
				<Button size="sm" variant="outline" onclick={() => attempt++}>
					Retry
				</Button>
			{:else}
				<ul class="list-disc ps-4 break-words">
					{#each result.failures as failure, index (index)}
						<li>
							{failure.kind === 'import' ? 'Import failed' : 'Indexing failed'} —
							{failure.path}: {failure.message}
						</li>
					{/each}
				</ul>
				{#if active && result.failures.length < importCount + indexCount}
					<Button size="sm" variant="outline" onclick={() => attempt++}>
						Refresh details
					</Button>
				{/if}
			{/if}
		</div>
	{/if}
</details>
