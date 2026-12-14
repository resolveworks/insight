<script module lang="ts">
	import { SvelteMap } from 'svelte/reactivity';
	import type { DocumentSelection } from '#lib/document-selection.svelte.js';
	import type { DocumentBatchReport } from '#lib/types/documents.js';
	import type { OcrSettings } from '#lib/types/ocr.js';

	type Batch = ReturnType<DocumentSelection['snapshot']> & {
		collectionName: string;
	} & (
			| { action: 'trash' }
			| { action: 'reextract'; settings: Promise<OcrSettings> }
		);

	type BatchRun = { action: Batch['action']; collectionName: string } & (
		| { status: 'running' }
		| { status: 'finished'; report: DocumentBatchReport }
		| { status: 'failed'; error: string }
	);

	// A run owns its collection's slot until it finishes, even off the Documents page.
	const runs = new SvelteMap<string, BatchRun>();
</script>

<script lang="ts">
	import { reextractDocuments, trashDocuments } from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import ConfirmDialog from './ConfirmDialog.svelte';
	import ReextractDialog from './ReextractDialog.svelte';

	interface Props {
		selection: DocumentSelection;
		collectionName: string;
		total: number;
		disabled: boolean;
		selectAllDisabled: boolean;
	}

	let { selection, collectionName, total, disabled, selectAllDisabled }: Props =
		$props();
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
	const running = $derived(
		feedback?.status === 'running' ? feedback.action : null,
	);
	const actionDisabled = $derived(
		disabled ||
			selection.count === 0 ||
			selection.matching ||
			confirmation !== null ||
			collectionRun?.status === 'running',
	);

	function openConfirmation(action: Batch['action']) {
		if (actionDisabled) return;
		const batch = { ...selection.snapshot(), collectionName };
		submitted = undefined;
		runs.delete(batch.collectionId);
		confirmation =
			action === 'trash'
				? { ...batch, action }
				: { ...batch, action, settings: getOcrSettings() };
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

	function confirmTrash(batch: Batch) {
		close();
		void run(batch, () =>
			trashDocuments(batch.collectionId, batch.documentIds),
		);
	}

	async function run(batch: Batch, action: () => Promise<DocumentBatchReport>) {
		if (runs.get(batch.collectionId)?.status === 'running') return;
		const label = {
			action: batch.action,
			collectionName: batch.collectionName,
		};
		submitted = { from: collectionId, target: batch.collectionId };
		runs.set(batch.collectionId, { ...label, status: 'running' });
		try {
			const report = await action();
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

{#if total > 0 || selection.count > 0 || selection.matching || running}
	<section
		aria-label="Document selection"
		class="flex flex-wrap items-center gap-2"
	>
		<Button
			variant="outline"
			size="sm"
			disabled={disabled ||
				selectAllDisabled ||
				selection.matching ||
				total === 0}
			onclick={selection.selectAll}
		>
			{selection.matching
				? 'Selecting matches…'
				: 'Select all matching documents'}
		</Button>
		<Button
			variant="ghost"
			size="sm"
			disabled={selection.count === 0 && !selection.matching}
			onclick={selection.clear}
		>
			Clear selection
		</Button>
		<Button
			variant="outline"
			size="sm"
			disabled={actionDisabled}
			onclick={() => openConfirmation('trash')}
		>
			Trash selected…
		</Button>
		<Button
			variant="outline"
			size="sm"
			disabled={actionDisabled}
			onclick={() => openConfirmation('reextract')}
		>
			Re-extract selected…
		</Button>
		<p aria-live="polite" class="text-xs text-neutral-500">
			{selection.count} selected{#if running && feedback}
				· {running === 'trash' ? 'Trashing' : 'Re-extracting'} in “{feedback.collectionName}”…
			{/if}
		</p>
	</section>
{/if}

{#if selection.error}<Alert>
		Couldn’t select matches: {selection.error}
	</Alert>{/if}
{#if feedback?.status === 'failed' && !confirmation}<Alert>
		{feedback.error}
	</Alert>{/if}
{#if feedback?.status === 'finished'}
	<p role="status" class="text-sm text-neutral-700">
		{feedback.action === 'trash' ? 'Trash' : 'Re-extraction'} in “{feedback.collectionName}”:
		{feedback.report.completed} completed, {feedback.report.skipped} skipped, {feedback
			.report.failed} failed.
	</p>
{/if}

{#if confirmation}
	{@const batch = confirmation}
	{@const runState = runs.get(batch.collectionId)}
	{@const count = batch.documentIds.length}
	{@const target = `${count} selected ${count === 1 ? 'document' : 'documents'} in “${batch.collectionName}”`}
	{@const scope = `View: ${batch.includeTrashed ? 'All' : 'Active'}${batch.query ? ` · Filename search: “${batch.query}”` : ''}.`}
	{#if batch.action === 'trash'}
		<ConfirmDialog
			title="Trash selected documents"
			message={`Trash ${target}? Trashed documents disappear from the active list and search for everyone. You can restore them from All. ${scope}`}
			confirmLabel="Trash documents"
			confirmDisabled={runState?.status === 'running'}
			onConfirm={() => confirmTrash(batch)}
			onCancel={close}
		/>
	{:else}
		<ReextractDialog
			title="Re-extract selected documents"
			settings={batch.settings}
			pending={runState?.status === 'running'}
			error={runState?.status === 'failed' ? runState.error : null}
			onEdit={() => dismissRunError(batch)}
			onConfirm={(preferences) =>
				run(batch, () =>
					reextractDocuments(
						batch.collectionId,
						batch.documentIds,
						preferences,
					),
				)}
			onClose={close}
		>
			<p class="text-sm text-neutral-600">
				Re-extract {target}? {scope}
			</p>
		</ReextractDialog>
	{/if}
{/if}
