<script lang="ts">
	import { resolve } from '$app/paths';
	import { followFromFileList } from '#lib/navigation/links.js';
	import { fileName as displayName, formatTimestamp } from '#lib/format.js';
	import type { FileSummary } from '#lib/types/files.js';
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import ListRow from './ListRow.svelte';

	interface Props {
		file: FileSummary;
		collectionId: string;
		onMove: () => void;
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
		file,
		collectionId,
		onMove,
		busy = false,
		selected,
		selectionDisabled,
		onSelect,
		rank,
		total,
		style,
		inert,
	}: Props = $props();

	const name = $derived(displayName(file.id, file.name));
	const membership = $derived(file.name === null ? null : file.membership);
	const active = $derived(membership?.state === 'active');
	const href = $derived(
		resolve(`collections/${collectionId}/files/${file.id}`),
	);
</script>

<ListRow
	{selected}
	{style}
	{inert}
	data-file-id={file.id}
	aria-posinset={rank + 1}
	aria-setsize={total ?? -1}
	href={active ? href : undefined}
	onlinkclick={(event) => followFromFileList(event, href)}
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
	{#if file.membership?.state === 'trashed'}
		<p class="truncate text-sm text-neutral-800" title={name}>{name}</p>
		<p class="truncate text-xs text-neutral-500">
			Trashed {formatTimestamp(file.membership.at)}
		</p>
	{:else}
		<div class="flex items-center gap-2">
			<span class="truncate text-sm text-neutral-800" title={name}>{name}</span>
			{#if file.partially_indexed === true}
				<span
					class="max-w-1/2 shrink-0 truncate rounded-sm bg-neutral-100 px-2 py-0.5 text-xs text-neutral-700"
					title="Partial search coverage"
				>
					Partial search coverage
				</span>
			{/if}
		</div>
		{#if file.status.status === 'waiting_for_content'}
			<p class="truncate text-xs text-neutral-500">Waiting for content</p>
		{:else if file.partially_indexed === null}
			<p class="truncate text-xs text-neutral-500">Text not indexed</p>
		{/if}
	{/if}
	{#snippet actions()}
		{#if membership?.state === 'trashed'}
			<Button
				variant="outline"
				size="sm"
				disabled={busy}
				onclick={onMove}
				label={`Restore ${name}`}
			>
				Restore
			</Button>
		{:else if active}
			<Button
				size="icon"
				variant="ghost"
				label={`Move ${name} to Trash`}
				disabled={busy}
				onclick={onMove}
			>
				<Icon name="trash" size="sm" />
			</Button>
		{/if}
	{/snippet}
</ListRow>
