<script module lang="ts">
	import { SvelteMap } from 'svelte/reactivity';
	import type {
		DocumentBatchAction,
		DocumentBatchReport,
	} from '#lib/types/documents.js';

	type BatchRun = { action: DocumentBatchAction; collectionName: string } & (
		| { status: 'running' }
		| { status: 'finished'; report: DocumentBatchReport }
		| { status: 'failed'; error: string }
	);

	// A run owns its collection's slot until it finishes, even off the Documents page.
	const runs = new SvelteMap<string, BatchRun>();
</script>

<script lang="ts">
	import { onDestroy } from 'svelte';
	import {
		previewDocumentBatch,
		reextractDocuments,
		trashDocuments,
	} from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import type { DocumentSelection } from '#lib/document-selection.svelte.js';
	import type { DocumentBatchPreview } from '#lib/types/documents.js';
	import type { OcrSettings } from '#lib/types/ocr.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import ConfirmDialog from './ConfirmDialog.svelte';
	import ReextractDialog from './ReextractDialog.svelte';

	interface Props {
		selection: DocumentSelection;
		collectionName: string;
		total: number;
		disabled: boolean;
	}

	type Batch = ReturnType<DocumentSelection['snapshot']> & {
		collectionName: string;
		action: DocumentBatchAction;
	};

	let { selection, collectionName, total, disabled }: Props = $props();
	let confirmation = $state.raw<{
		batch: Batch;
		preview: DocumentBatchPreview;
		settings: OcrSettings | null;
	} | null>(null);
	let preparing = $state.raw<{ source: DocumentSelection } | null>(null);
	let previewError = $state<string | null>(null);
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
			preparing !== null ||
			confirmation !== null ||
			collectionRun?.status === 'running',
	);

	$effect(() => {
		if (preparing && (disabled || selection !== preparing.source)) {
			preparing = null;
		}
	});
	onDestroy(() => {
		preparing = null;
	});

	async function prepare(action: DocumentBatchAction) {
		if (actionDisabled) return;
		const request = { source: selection };
		const batch = { ...selection.snapshot(), collectionName, action };
		const isCurrent = () =>
			preparing === request && selection === request.source && !disabled;
		preparing = request;
		previewError = null;
		submitted = undefined;
		runs.delete(batch.collectionId);
		try {
			const preview = await previewDocumentBatch(
				batch.collectionId,
				batch.documentIds,
				action,
			);
			if (!isCurrent()) return;
			const settings =
				action === 'reextract' && preview.eligible > 0
					? await getOcrSettings()
					: null;
			if (!isCurrent()) return;
			// Once open, the dialog keeps the original scope and IDs.
			confirmation = { batch, preview, settings };
		} catch (e) {
			if (isCurrent()) previewError = describeError(e);
		} finally {
			if (preparing === request) preparing = null;
		}
	}

	function dismissRunError(batch: Batch) {
		if (runs.get(batch.collectionId)?.status === 'failed') {
			runs.delete(batch.collectionId);
		}
	}

	function close() {
		if (confirmation) dismissRunError(confirmation.batch);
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
			if (confirmation?.batch === batch) close();
		} catch (e) {
			runs.set(batch.collectionId, {
				...label,
				status: 'failed',
				error: describeError(e),
			});
		}
	}
</script>

{#if total > 0 || selection.count > 0 || selection.matching || preparing || running}
	<section
		aria-label="Document selection"
		class="flex flex-wrap items-center gap-2"
	>
		<Button
			variant="outline"
			size="sm"
			disabled={disabled || selection.matching || total === 0}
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
			onclick={() => prepare('trash')}
		>
			Trash selected…
		</Button>
		<Button
			variant="outline"
			size="sm"
			disabled={actionDisabled}
			onclick={() => prepare('reextract')}
		>
			Re-extract selected…
		</Button>
		<p aria-live="polite" class="text-xs text-neutral-500">
			{selection.count} selected{preparing
				? ' · Checking eligibility…'
				: ''}{#if running && feedback}
				· {running === 'trash' ? 'Trashing' : 'Re-extracting'} in “{feedback.collectionName}”…
			{/if}
		</p>
	</section>
{/if}

{#if selection.error}<Alert>
		Couldn’t select matches: {selection.error}
	</Alert>{/if}
{#if previewError}<Alert>{previewError}</Alert>{/if}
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
	{@const { batch, preview, settings } = confirmation}
	{@const runState = runs.get(batch.collectionId)}
	{@const scope = `“${batch.collectionName}” · ${batch.includeTrashed ? 'All documents' : 'Active documents'} · ${batch.query ? `Filename search: “${batch.query}”` : 'No filename filter'}.`}
	{@const counts = `${scope} ${preview.selected} selected, ${preview.eligible} eligible now; this count may change.`}
	{#if settings !== null}
		<ReextractDialog
			title="Re-extract selected documents"
			{settings}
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
				{counts} Eligibility is checked again when re-extraction starts.
			</p>
		</ReextractDialog>
	{:else}
		{@const trash = batch.action === 'trash'}
		<ConfirmDialog
			title={trash
				? 'Trash selected documents'
				: 'Re-extract selected documents'}
			message={`${counts} ${preview.eligible === 0 ? 'None of the selected documents can be acted on right now.' : 'Eligibility is checked again when trashing starts. Trashed documents disappear from the active list and search for everyone syncing this collection. You can restore them from All.'}`}
			confirmLabel={trash ? 'Trash documents' : 'Re-extract'}
			confirmDisabled={preview.eligible === 0 || runState?.status === 'running'}
			onConfirm={trash ? () => confirmTrash(batch) : close}
			onCancel={close}
		/>
	{/if}
{/if}
