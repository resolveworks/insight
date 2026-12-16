<script module lang="ts">
	import { SvelteMap } from 'svelte/reactivity';
	import type { DocumentSelection } from '#lib/document-selection.svelte.js';
	import type { DocumentBatchReport } from '#lib/types/documents.js';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';

	type Batch = ReturnType<DocumentSelection['snapshot']> & {
		collectionName: string;
		settings: Promise<OcrSettings>;
	};
	type BatchRun = { collectionName: string } & (
		| { status: 'running' }
		| { status: 'finished'; report: DocumentBatchReport }
		| { status: 'failed'; error: string }
	);

	// A run owns its collection's slot until it finishes, even off the Documents page.
	const runs = new SvelteMap<string, BatchRun>();
</script>

<script lang="ts">
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import { documentCountLabel } from '#lib/api/collection.js';
	import { reextractDocuments } from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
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
	let confirmation = $state.raw<Batch | null>(null);
	let submitted = $state.raw<{ from: string; target: string }>();

	const collectionId = $derived(selection.scope.collectionId);
	const collectionRun = $derived(runs.get(collectionId));
	// If a frozen dialog was confirmed from another listing, show its feedback there
	// too, without using it to lock that listing's own collection.
	const feedback = $derived(
		collectionRun?.status !== 'running' && submitted?.from === collectionId
			? (runs.get(submitted.target) ?? collectionRun)
			: collectionRun,
	);
	const actionDisabled = $derived(
		disabled ||
			selection.matching ||
			selection.moving !== null ||
			confirmation !== null ||
			collectionRun?.status === 'running',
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
		submitted = undefined;
		runs.delete(collectionId);
		confirmation = {
			...selection.snapshot(),
			collectionName,
			settings: getOcrSettings(),
		};
	}

	function dismissRunError(batch: Batch) {
		if (runs.get(batch.collectionId)?.status === 'failed') {
			runs.delete(batch.collectionId);
		}
	}

	function close() {
		if (confirmation) dismissRunError(confirmation);
		confirmation = null;
	}

	async function reextract(batch: Batch, preferences: OcrPreferences) {
		if (runs.get(batch.collectionId)?.status === 'running') return;
		const label = {
			collectionName: batch.collectionName,
		};
		submitted = { from: collectionId, target: batch.collectionId };
		runs.set(batch.collectionId, { ...label, status: 'running' });
		try {
			const report = await reextractDocuments(
				batch.collectionId,
				batch.documentIds,
				preferences,
			);
			runs.set(batch.collectionId, { ...label, status: 'finished', report });
			if (confirmation === batch) close();
		} catch (e) {
			runs.set(batch.collectionId, {
				...label,
				status: 'failed',
				error: describeError(e),
			});
		}
	}
</script>

{#if total > 0 || selection.count || selection.matching || summary || selection.result || selection.moving || feedback}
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
		{:else if feedback?.status === 'running'}
			<p role="status" class="ml-auto text-sm text-neutral-700">
				Re-extracting in “{feedback.collectionName}”…
			</p>
		{:else if feedback?.status === 'finished'}
			{@const { completed, skipped, failed } = feedback.report}
			{@const results = [
				`${completed} completed`,
				skipped && `${skipped} skipped`,
				failed && `${failed} failed`,
			]
				.filter(Boolean)
				.join(', ')}
			<p role="status" class="ml-auto text-sm text-neutral-700">
				Re-extraction in “{feedback.collectionName}”: {results}.
			</p>
		{/if}
	</section>
{/if}

{#if selection.error}<Alert>
		Couldn’t select documents: {selection.error}
	</Alert>{/if}
{#if selection.moveError}<Alert>{selection.moveError}</Alert>{/if}
{#if feedback?.status === 'failed' && !confirmation}<Alert>
		{feedback.error}
	</Alert>{/if}

{#if confirmation}
	{@const batch = confirmation}
	{@const runState = runs.get(batch.collectionId)}
	{@const count = batch.documentIds.length}
	{@const target = `${count} selected ${count === 1 ? 'document' : 'documents'} in “${batch.collectionName}”`}
	<ReextractDialog
		title="Re-extract selected documents"
		settings={batch.settings}
		pending={runState?.status === 'running'}
		error={runState?.status === 'failed' ? runState.error : null}
		onEdit={() => dismissRunError(batch)}
		onConfirm={(preferences) => reextract(batch, preferences)}
		onClose={close}
	>
		<p class="text-sm text-neutral-600">
			Re-extract {target}? {batch.query ? `Search: “${batch.query}”` : ''}
		</p>
	</ReextractDialog>
{/if}
