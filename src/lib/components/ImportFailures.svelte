<script lang="ts">
	import Alert from './Alert.svelte';
	import type { FailedImport } from '#lib/types/documents.js';

	interface Props {
		failures: FailedImport[];
	}

	let { failures }: Props = $props();
</script>

{#if failures.length > 0}
	<Alert variant="warning">
		<p class="font-medium">Some files could not be imported.</p>
		<ul class="mt-1 list-disc ps-5">
			{#each failures as failure, index (index)}
				<li>{failure.path}: {failure.message}</li>
			{/each}
		</ul>
	</Alert>
{/if}
