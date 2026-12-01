<script lang="ts">
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import ListRow from './ListRow.svelte';
	import { documentName as displayName, formatUnitCount } from '#lib/format.js';
	import type {
		DocumentStatus,
		DocumentSummary,
		FailureKind,
	} from '#lib/types/documents.js';

	interface Props {
		document: DocumentSummary;
		href: string;
		onTrash: (document: DocumentSummary) => void;
		onRetry: (document: DocumentSummary) => void;
		onProcess: (document: DocumentSummary) => void;
		busy?: boolean;
	}

	let {
		document,
		href,
		onTrash,
		onRetry,
		onProcess,
		busy = false,
	}: Props = $props();

	const name = $derived(displayName(document.id, document.name));
	const active = $derived(document.membership?.state === 'active');

	function failureLabel(kind: FailureKind): string {
		switch (kind) {
			case 'too_large':
				return 'file too large';
			case 'unsupported':
				return 'unsupported format';
			case 'corrupt':
				return 'unreadable file';
			case 'extractor':
				return 'extraction error';
		}
	}

	function statusLine(status: DocumentStatus): string {
		switch (status.status) {
			case 'waiting_for_content':
				return 'Waiting for content';
			case 'pending':
				return 'Pending extraction';
			case 'waiting_for_evidence':
				return 'Waiting for content';
			case 'ready':
				return status.units === undefined
					? 'Extracted'
					: formatUnitCount(status.units);
			case 'failed':
				return `Extraction failed (${failureLabel(status.kind)}): ${status.message}`;
		}
	}
</script>

<ListRow href={active ? href : undefined}>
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
	<p
		class="mt-1 text-xs {document.status.status === 'failed'
			? 'text-neutral-700'
			: 'text-neutral-500'}"
	>
		{statusLine(document.status)}
	</p>
	{#snippet actions()}
		<div class="flex items-center gap-2">
			{#if document.status.status === 'failed'}
				<Button
					variant="outline"
					size="sm"
					disabled={busy}
					onclick={() => onRetry(document)}
				>
					Retry extraction
				</Button>
			{:else if document.status.status === 'pending'}
				<Button
					variant="outline"
					size="sm"
					disabled={busy}
					onclick={() => onProcess(document)}
				>
					Process
				</Button>
			{/if}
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
