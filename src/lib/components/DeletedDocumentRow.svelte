<script lang="ts">
	import Button from './Button.svelte';
	import ListRow from './ListRow.svelte';
	import {
		documentName as displayName,
		formatTimestamp,
		shortenId,
	} from '#lib/format.js';
	import type {
		DocumentSummary,
		MembershipView,
	} from '#lib/types/documents.js';

	interface Props {
		document: DocumentSummary;
		trashed: Extract<MembershipView, { state: 'trashed' }>;
		onRestore: (document: DocumentSummary) => void;
		busy?: boolean;
	}

	let { document, trashed, onRestore, busy = false }: Props = $props();

	const name = $derived(displayName(document.id, document.name));
</script>

<ListRow>
	<p class="text-sm text-neutral-800">{name}</p>
	<p class="mt-1 text-xs text-neutral-500">
		Deleted by {shortenId(trashed.by)} · {formatTimestamp(trashed.at)}
	</p>
	{#snippet actions()}
		<Button
			variant="outline"
			size="sm"
			disabled={busy}
			onclick={() => onRestore(document)}
		>
			Restore
		</Button>
	{/snippet}
</ListRow>
