<script lang="ts">
	import { resolve } from '$app/paths';
	import { followFromDocumentList } from '#lib/navigation/links.js';
	import {
		documentName as displayName,
		formatTimestamp,
		shortenId,
	} from '#lib/format.js';
	import type { DocumentSummary } from '#lib/types/documents.js';
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import ListRow from './ListRow.svelte';

	interface Props {
		document: DocumentSummary;
		collectionId: string;
		onTrash: (document: DocumentSummary) => void;
		onRestore: (document: DocumentSummary) => void;
		busy?: boolean;
		selected: boolean;
		selectionDisabled: boolean;
		onSelect: (selected: boolean) => void;
		rank: number;
		total?: number;
		style: string;
		inert: boolean;
	}

	let {
		document,
		collectionId,
		onTrash,
		onRestore,
		busy = false,
		selected,
		selectionDisabled,
		onSelect,
		rank,
		total,
		style,
		inert,
	}: Props = $props();

	const name = $derived(displayName(document.id, document.name));
	const membership = $derived(
		document.name === null ? null : document.membership,
	);
	const active = $derived(membership?.state === 'active');
	const href = $derived(
		resolve(`collections/${collectionId}/documents/${document.id}`),
	);
</script>

<ListRow
	{style}
	{inert}
	data-document-id={document.id}
	aria-posinset={rank + 1}
	aria-setsize={total ?? -1}
	href={active ? href : undefined}
	onlinkclick={(event) => followFromDocumentList(event, href)}
>
	{#snippet leading()}
		<input
			type="checkbox"
			aria-label={`Select ${name}`}
			class="size-4 shrink-0 accent-neutral-800 focus-visible:focus-ring"
			checked={selected}
			disabled={selectionDisabled || (membership === null && !selected)}
			onchange={(event) => onSelect(event.currentTarget.checked)}
		/>
	{/snippet}
	{#if document.membership?.state === 'trashed'}
		<p class="truncate text-sm text-neutral-800" title={name}>{name}</p>
		<p class="mt-1 truncate text-xs text-neutral-500">
			Trashed by {shortenId(document.membership.by)} · {formatTimestamp(
				document.membership.at,
			)}
		</p>
	{:else}
		<div class="flex items-center gap-2">
			<span class="truncate text-sm text-neutral-800" title={name}>{name}</span>
			{#if document.partially_indexed === true}
				<span
					class="max-w-1/2 shrink-0 truncate rounded-sm bg-neutral-100 px-2 py-0.5 text-xs text-neutral-700"
					title="Partial search coverage"
				>
					Partial search coverage
				</span>
			{/if}
		</div>
		<p class="mt-1 truncate text-xs text-neutral-500">
			{document.status.status === 'ready' ? 'Extracted' : 'Waiting for content'}
		</p>
	{/if}
	{#snippet actions()}
		{#if membership?.state === 'trashed'}
			<Button
				variant="outline"
				size="sm"
				disabled={busy}
				onclick={() => onRestore(document)}
			>
				Restore
			</Button>
		{:else if active}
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
	{/snippet}
</ListRow>
