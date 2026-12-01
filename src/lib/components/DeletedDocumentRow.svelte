<script lang="ts">
	import Button from './Button.svelte';
	import ListRow from './ListRow.svelte';
	import {
		documentName as displayName,
		formatTimestamp,
		shortenId,
	} from '#lib/format.js';
	import type { DocumentSummary } from '#lib/types/documents.js';

	interface Props {
		document: DocumentSummary;
		onRestore: (document: DocumentSummary) => void;
		busy?: boolean;
	}

	let { document, onRestore, busy = false }: Props = $props();

	const name = $derived(displayName(document.id, document.name));
	const trashed = $derived(
		document.membership?.state === 'trashed' ? document.membership : null,
	);
</script>

<ListRow>
	<p class="text-sm text-neutral-800">{name}</p>
	{#if trashed}
		<p class="mt-1 text-xs text-neutral-500">
			Deleted by {shortenId(trashed.by)} · {formatTimestamp(trashed.at)}
		</p>
	{:else}
		<p class="mt-1 text-xs text-neutral-500">Waiting for membership</p>
	{/if}
	{#snippet actions()}
		<Button
			variant="outline"
			size="sm"
			disabled={busy || !trashed}
			onclick={() => onRestore(document)}
		>
			Restore
		</Button>
	{/snippet}
</ListRow>
