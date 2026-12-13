<script lang="ts">
	import Button from '#lib/components/Button.svelte';
	import type { ImportFailure } from '#lib/types/documents.js';

	let { failures }: { failures: ImportFailure[] } = $props();
	const pageSize = 5;
	let start = $state(0);
	const end = $derived(Math.min(start + pageSize, failures.length));
</script>

<section
	class="rounded-lg border border-neutral-300 bg-neutral-100 p-4 text-sm text-neutral-800"
>
	<h2 id="import-failures" class="font-medium">Import failures</h2>
	<ul
		aria-labelledby="import-failures"
		class="mt-2 list-disc space-y-1 ps-4 break-words"
	>
		{#each failures.slice(start, end) as failure, index (index)}
			<li>{failure.path}: {failure.message}</li>
		{/each}
	</ul>
	{#if failures.length > pageSize}
		<div class="mt-2 flex items-center gap-2">
			<Button
				size="sm"
				variant="outline"
				disabled={start === 0}
				onclick={() => (start -= pageSize)}
			>
				Previous failures
			</Button>
			<span role="status">{start + 1}–{end} of {failures.length}</span>
			<Button
				size="sm"
				variant="outline"
				disabled={end === failures.length}
				onclick={() => (start += pageSize)}
			>
				Next failures
			</Button>
		</div>
	{/if}
</section>
