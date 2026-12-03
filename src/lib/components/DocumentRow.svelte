<script lang="ts">
	import { followSource } from '#lib/navigation/source-origin.js';
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import ListRow from './ListRow.svelte';
	import { documentName as displayName } from '#lib/format.js';
	import type {
		DocumentStatus,
		DocumentSummary,
	} from '#lib/types/documents.js';

	interface Props {
		document: DocumentSummary;
		href: string;
		onTrash: (document: DocumentSummary) => void;
		busy?: boolean;
	}

	let { document, href, onTrash, busy = false }: Props = $props();

	const name = $derived(displayName(document.id, document.name));
	const active = $derived(document.membership?.state === 'active');

	function statusLine(status: DocumentStatus): string {
		switch (status.status) {
			case 'waiting_for_content':
				return 'Waiting for content';
			case 'waiting_for_evidence':
				return 'Waiting for content';
			case 'ready':
				return 'Extracted';
		}
	}
</script>

<ListRow
	href={active ? href : undefined}
	onlinkclick={(event) => followSource(event, href, 'Back to documents')}
>
	<div class="flex flex-wrap items-center gap-2">
		<span class="text-sm text-neutral-800">{name}</span>
		{#if document.partially_indexed === true}
			<span
				class="rounded-sm bg-neutral-100 px-2 py-0.5 text-xs text-neutral-700"
			>
				Partial search coverage
			</span>
		{/if}
	</div>
	<p class="mt-1 text-xs text-neutral-500">
		{statusLine(document.status)}
	</p>
	{#snippet actions()}
		<div class="flex items-center gap-2">
			{#if active}
				<Button
					size="icon"
					variant="ghost"
					label="Trash document"
					disabled={busy}
					onclick={() => onTrash(document)}
				>
					<Icon name="trash" size="sm" />
				</Button>
			{/if}
		</div>
	{/snippet}
</ListRow>
