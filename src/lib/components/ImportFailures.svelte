<script lang="ts">
	import Alert from './Alert.svelte';
	import { documentName } from '#lib/format.js';
	import type { ImportReport } from '#lib/types/documents.js';

	interface Props {
		report: ImportReport;
	}

	let { report }: Props = $props();

	const acceptedLabel = $derived(
		`${report.accepted.length} ${
			report.accepted.length === 1 ? 'file' : 'files'
		} accepted.`,
	);
</script>

{#if report.accepted.length > 0}
	<div
		role="status"
		class="rounded-lg border border-neutral-300 bg-neutral-100 p-4 text-sm text-neutral-800"
	>
		<p class="font-medium">{acceptedLabel}</p>
		<ul class="mt-1 flex flex-col gap-1">
			{#each report.accepted as accepted (accepted.path)}
				<li>
					<span class="font-medium">
						{documentName(accepted.document_id, accepted.name)}
					</span>
					{#if accepted.duplicate}
						— already in this collection; its existing name is unchanged.
					{:else}
						— imported.
					{/if}
					<span class="text-xs text-neutral-500">{accepted.path}</span>
				</li>
			{/each}
		</ul>
	</div>
{/if}

{#if report.failed.length > 0}
	<Alert variant="warning">
		<p class="font-medium">Some files could not be imported.</p>
		<ul class="mt-1 list-disc ps-5">
			{#each report.failed as failure, index (index)}
				<li>{failure.path}: {failure.message}</li>
			{/each}
		</ul>
	</Alert>
{/if}
