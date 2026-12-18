<script lang="ts">
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { documentCountLabel } from '#lib/api/collection.js';
	import type { DocumentSelection } from '#lib/document-selection.svelte.js';
	import { pipelineProgressFor } from '#lib/pipeline.svelte.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import ReextractDialog from './ReextractDialog.svelte';

	interface Props {
		selection: DocumentSelection;
		focusSearch: () => void;
		collectionName: string;
		total: number;
		summary: string;
		disabled: boolean;
		selectAllDisabled: boolean;
	}

	let {
		selection,
		focusSearch,
		collectionName,
		total,
		summary,
		disabled,
		selectAllDisabled,
	}: Props = $props();
	type Batch = ReturnType<DocumentSelection['snapshot']> & {
		collectionName: string;
	};
	let confirmation = $state.raw<Batch | null>(null);
	let submissionError = $state<string | null>(null);
	const collectionId = $derived(selection.scope.collectionId);
	const actionDisabled = $derived(
		disabled ||
			selection.matching ||
			selection.moving !== null ||
			confirmation !== null ||
			pipelineProgressFor(collectionId)?.reextraction?.active,
	);
	const all = $derived(
		!selection.matching && total > 0 && selection.count === total,
	);
	const partial = $derived(selection.count > 0 && !all);
	const moveSummary = $derived.by(() => {
		if (!selection.result) return '';
		const { completed, skipped, failed } = selection.result.report;
		return [
			`${documentCountLabel(completed)} ${selection.result.action === 'restore' ? 'restored' : 'moved to Trash'}.`,
			skipped && `${skipped} skipped.`,
			failed && `${failed} failed.`,
		]
			.filter(Boolean)
			.join(' ');
	});

	let master = $state<HTMLInputElement>();

	// Keep the result through a refresh, but not after leaving the listing.
	$effect(() => selection.dismissResult);

	async function toolbarAction(action: () => void | Promise<void>) {
		const origin = selection;
		await action();
		await tick();
		if (selection !== origin || document.activeElement !== document.body)
			return;
		if (master && !master.disabled) master.focus();
		else focusSearch();
	}

	function openConfirmation() {
		selection.dismissResult();
		submissionError = null;
		confirmation = { ...selection.snapshot(), collectionName };
	}
</script>

{#if total > 0 || selection.count || selection.matching || summary || selection.result || selection.moving}
	<section
		aria-label="Document selection"
		class="flex min-h-8.5 flex-wrap items-center gap-2 border-l border-transparent pl-4 max-sm:gap-1 max-sm:[&>button]:px-2"
	>
		{#if total > 0}
			<input
				type="checkbox"
				bind:this={master}
				aria-label={selection.scope.query
					? 'Select all matching documents'
					: 'Select all documents'}
				class="mr-2 size-4 shrink-0 accent-neutral-800 focus-visible:focus-ring"
				disabled={disabled ||
					selectAllDisabled ||
					selection.matching ||
					selection.moving !== null}
				checked={all}
				indeterminate={partial}
				onchange={(event) => {
					// The matching IDs, not the native toggle, determine the final state.
					event.currentTarget.checked = all;
					event.currentTarget.indeterminate = partial;
					if (all) selection.clear();
					else void toolbarAction(selection.selectAll);
				}}
			/>
		{/if}
		<p
			aria-live={selectAllDisabled && !selection.count ? 'off' : 'polite'}
			class="text-sm text-neutral-600 tabular-nums"
		>
			{selection.matching
				? 'Selecting documents…'
				: selection.count
					? `${selection.count} selected`
					: summary}
		</p>
		{#if selection.count || selection.matching}
			<Button
				variant="outline"
				size="sm"
				onclick={() => toolbarAction(selection.clear)}
			>
				{selection.matching ? 'Cancel selection' : 'Clear selection'}
			</Button>
			{#if !selection.matching}
				{#if !selection.scope.trashed}
					<Button
						variant="outline"
						size="sm"
						disabled={actionDisabled}
						onclick={openConfirmation}
					>
						Re-extract…
					</Button>
				{/if}
				<Button
					variant="outline"
					size="sm"
					disabled={actionDisabled}
					onclick={() => toolbarAction(selection.move)}
				>
					{selection.scope.trashed ? 'Restore' : 'Move to Trash'}
				</Button>
			{/if}
		{/if}
		{#if selection.moving}
			<p role="status" class="ml-auto text-sm text-neutral-600">
				{selection.moving === 'restore' ? 'Restoring…' : 'Moving to Trash…'}
			</p>
		{:else if selection.result}
			<p role="status" class="ml-auto text-sm text-neutral-700">
				{moveSummary}
				{#if !selection.scope.trashed && selection.result.action === 'trash' && selection.result.report.completed}
					<a
						class="ml-1 font-medium underline underline-offset-2 focus-visible:focus-ring"
						href={resolve(`collections/${collectionId}/documents?view=trash`)}
					>
						View Trash
					</a>
				{/if}
			</p>
		{/if}
	</section>
{/if}

{#if selection.error}<Alert>
		Couldn’t select documents: {selection.error}
	</Alert>{/if}
{#if selection.moveError}<Alert>{selection.moveError}</Alert>{/if}
{#if submissionError}<Alert>{submissionError}</Alert>{/if}

{#if confirmation}
	{@const batch = confirmation}
	{@const count = batch.documentIds.length}
	{@const target = `${count} selected ${count === 1 ? 'document' : 'documents'} in “${batch.collectionName}”`}
	<ReextractDialog
		title="Re-extract selected documents"
		collectionId={batch.collectionId}
		documentIds={batch.documentIds}
		onError={(error) => (submissionError = error)}
		onClose={() => (confirmation = null)}
	>
		<p class="text-sm text-neutral-600">
			Re-extract {target}? {batch.query ? `Search: “${batch.query}”` : ''}
		</p>
	</ReextractDialog>
{/if}
