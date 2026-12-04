<script lang="ts">
	import { resolve } from '$app/paths';
	import { createExtraction, selectExtraction } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import { buttonClasses } from '#lib/components/button-classes.js';
	import Modal from '#lib/components/Modal.svelte';
	import OcrPreferenceFields from '#lib/components/OcrPreferenceFields.svelte';
	import { formatTimestamp } from '#lib/format.js';
	import {
		ocrEngineLabels,
		ocrLanguageLabel,
		ocrPaddleModelLabels,
		ocrTessdataLabels,
	} from '#lib/ocr-labels.js';
	import type { OcrPreferences } from '#lib/types/ocr.js';
	import type { PageData } from './$types';

	interface Props extends NonNullable<PageData['extractionActions']> {
		collectionId: string;
		documentId: string;
	}

	let { collectionId, documentId, history, ocr }: Props = $props();
	let expanded = $state(false);
	let draft = $state<OcrPreferences | null>(null);
	type Action =
		| { kind: 'create'; preferences: OcrPreferences }
		| { kind: 'select'; revision: string };
	let pending = $state<Action | null>(null);
	let actionError = $state<string | null>(null);

	function openReextract() {
		if (ocr.settings === null) return;
		draft = ocr.settings.preferences;
		actionError = null;
	}

	function closeReextract() {
		draft = null;
		actionError = null;
	}

	function formatRecipe(ocr: OcrPreferences): string {
		const parts = [ocrEngineLabels[ocr.engine]];
		if (ocr.languages.length > 0) {
			parts.push(
				`Languages: ${ocr.languages.map(ocrLanguageLabel).join(', ')}`,
			);
		}
		if (ocr.engine !== 'paddleocr' && ocr.tessdata !== null) {
			parts.push(`Tesseract packs: ${ocrTessdataLabels[ocr.tessdata]}`);
		}
		if (ocr.engine !== 'tesseract' && ocr.paddle_model !== null) {
			parts.push(`Model: ${ocrPaddleModelLabels[ocr.paddle_model]}`);
		}
		return parts.join(' · ');
	}

	async function run(action: Action) {
		pending = action;
		actionError = null;
		try {
			if (action.kind === 'create') {
				await createExtraction(collectionId, documentId, action.preferences);
				closeReextract();
				expanded = true;
			} else {
				await selectExtraction(collectionId, documentId, action.revision);
			}
		} catch (error) {
			const what =
				action.kind === 'create' ? 're-extract document' : 'select extraction';
			actionError = `Failed to ${what}: ${describeError(error)}`;
		} finally {
			pending = null;
		}
	}
</script>

<div class="space-y-3">
	<Button
		variant="outline"
		size="sm"
		disabled={pending !== null || ocr.settings === null}
		onclick={openReextract}
	>
		{pending?.kind === 'create' && draft === null
			? 'Re-extracting…'
			: 'Re-extract…'}
	</Button>
	{#if ocr.settings === null}
		<Alert>Couldn’t load OCR preferences: {ocr.error}</Alert>
	{/if}
	{#if actionError && draft === null}<Alert>{actionError}</Alert>{/if}

	{#if history.entries !== null}
		<details
			bind:open={expanded}
			class="rounded-lg border border-neutral-300 px-4 py-3 text-sm text-neutral-800"
		>
			<summary class="cursor-pointer font-medium">Extraction history</summary>
			<p class="mt-2 text-neutral-600">
				Re-extracting saves a new version without changing the current
				extraction used for search and research.
			</p>
			{#if history.entries.length === 0}
				<p class="mt-2 text-neutral-600">No extractions yet.</p>
			{:else}
				<ol
					aria-label="Extraction revisions"
					class="mt-2 divide-y divide-neutral-200"
				>
					{#each history.entries as entry (entry.revision)}
						<li class="space-y-2 py-3">
							<div class="flex flex-wrap items-baseline gap-x-3 gap-y-1">
								{#if entry.created_at !== null}
									<time class="font-medium" datetime={entry.created_at}>
										{formatTimestamp(entry.created_at)}
									</time>
								{:else}
									<span class="text-neutral-600">
										Creation time unavailable
									</span>
								{/if}
								{#if entry.current}<span class="font-medium">Current</span>{/if}
								{#if !entry.available}<span class="text-neutral-600">
										Not available on this device
									</span>{/if}
							</div>
							<p class="font-mono text-xs wrap-anywhere text-neutral-600">
								{entry.revision}
							</p>
							<p class="text-neutral-600">
								Requested OCR: {entry.ocr === null
									? 'Unavailable'
									: formatRecipe(entry.ocr)}
							</p>
							<div class="flex flex-wrap gap-2">
								{#if entry.available}
									<a
										class={buttonClasses('outline', 'sm')}
										href={resolve(
											`collections/${collectionId}/documents/${documentId}?${new URLSearchParams({ rev: entry.revision })}`,
										)}
									>
										Open extraction
									</a>
								{:else}
									<Button variant="outline" size="sm" disabled>
										Open extraction
									</Button>
								{/if}
								<Button
									variant="outline"
									size="sm"
									disabled={pending !== null ||
										entry.current ||
										!entry.available}
									onclick={() =>
										run({ kind: 'select', revision: entry.revision })}
								>
									{pending?.kind === 'select' &&
									pending.revision === entry.revision
										? 'Selecting…'
										: 'Use for search and research'}
								</Button>
							</div>
						</li>
					{/each}
				</ol>
			{/if}
		</details>
	{:else}
		<Alert>Failed to load extraction history: {history.error}</Alert>
	{/if}
</div>

{#if ocr.settings !== null && draft !== null}
	{@const preferences = draft}
	<Modal title="Re-extract document" onClose={closeReextract}>
		<p class="text-sm text-neutral-600" role="status">
			{#if pending?.kind === 'create'}
				You can close this dialog while re-extraction runs.
			{:else}
				These settings start with your saved OCR defaults. Changes apply only to
				this run. The new extraction won’t replace the current one.
			{/if}
		</p>
		<OcrPreferenceFields
			settings={ocr.settings}
			{preferences}
			disabled={pending !== null}
			onEdit={(edited) => {
				draft = edited;
				actionError = null;
			}}
		/>
		{#if actionError}<Alert>{actionError}</Alert>{/if}
		{#snippet footer()}
			<Button variant="outline" onclick={closeReextract} autofocus>
				{pending?.kind === 'create' ? 'Close' : 'Cancel'}
			</Button>
			<Button
				variant="solid"
				disabled={pending !== null}
				onclick={() =>
					run({ kind: 'create', preferences: $state.snapshot(preferences) })}
			>
				{pending?.kind === 'create' ? 'Re-extracting…' : 'Re-extract'}
			</Button>
		{/snippet}
	</Modal>
{/if}
