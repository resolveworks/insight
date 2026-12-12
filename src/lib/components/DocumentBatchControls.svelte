<script lang="ts">
	import {
		previewDocumentBatch,
		reextractDocuments,
		trashDocuments,
	} from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import type { DocumentSelection } from '#lib/document-selection.svelte.js';
	import type {
		DocumentBatchAction,
		DocumentBatchPreview,
		DocumentBatchReport,
	} from '#lib/types/documents.js';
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

	interface Batch {
		collectionId: string;
		collectionName: string;
		documentIds: string[];
		action: DocumentBatchAction;
	}

	let { selection, collectionName, total, disabled }: Props = $props();
	let confirmation = $state.raw<{
		batch: Batch;
		preview: DocumentBatchPreview;
		settings: OcrSettings | null;
	} | null>(null);
	let preparing = $state(false);
	let running = $state<DocumentBatchAction | null>(null);
	let error = $state<string | null>(null);
	let result = $state.raw<{
		action: DocumentBatchAction;
		collectionName: string;
		report: DocumentBatchReport;
	} | null>(null);

	const actionDisabled = $derived(
		disabled ||
			selection.count === 0 ||
			selection.matching ||
			preparing ||
			confirmation !== null ||
			running !== null,
	);

	async function prepare(action: DocumentBatchAction) {
		// Neither a listing refresh nor a new selection can retarget this confirmation.
		const batch = { ...selection.snapshot(), collectionName, action };
		preparing = true;
		error = null;
		result = null;
		try {
			const preview = await previewDocumentBatch(
				batch.collectionId,
				batch.documentIds,
				action,
			);
			const settings =
				action === 'reextract' && preview.eligible > 0
					? await getOcrSettings()
					: null;
			confirmation = { batch, preview, settings };
		} catch (e) {
			error = describeError(e);
		} finally {
			preparing = false;
		}
	}

	function close() {
		confirmation = null;
		error = null;
	}

	function confirmTrash(batch: Batch) {
		close();
		void run(batch, () =>
			trashDocuments(batch.collectionId, batch.documentIds),
		);
	}

	async function run(batch: Batch, action: () => Promise<DocumentBatchReport>) {
		running = batch.action;
		error = null;
		try {
			const report = await action();
			result = {
				action: batch.action,
				collectionName: batch.collectionName,
				report,
			};
			close();
		} catch (e) {
			error = describeError(e);
		} finally {
			running = null;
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
				: ''}{running === 'trash' ? ' · Trashing…' : ''}{running === 'reextract'
				? ' · Re-extracting…'
				: ''}
		</p>
	</section>
{/if}

{#if selection.error}<Alert>
		Couldn’t select matches: {selection.error}
	</Alert>{/if}
{#if error && !confirmation}<Alert>{error}</Alert>{/if}
{#if result}
	<p role="status" class="text-sm text-neutral-700">
		{result.action === 'trash' ? 'Trash' : 'Re-extraction'} in “{result.collectionName}”:
		{result.report.completed} completed, {result.report.skipped} skipped, {result
			.report.failed} failed.
	</p>
{/if}

{#if confirmation}
	{@const { batch, preview, settings } = confirmation}
	{@const counts = `“${batch.collectionName}”: ${preview.selected} selected, ${preview.eligible} eligible.`}
	{#if settings !== null}
		<ReextractDialog
			title="Re-extract selected documents"
			{settings}
			pending={running !== null}
			{error}
			onEdit={() => (error = null)}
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
			confirmDisabled={preview.eligible === 0}
			onConfirm={trash ? () => confirmTrash(batch) : close}
			onCancel={close}
		/>
	{/if}
{/if}
