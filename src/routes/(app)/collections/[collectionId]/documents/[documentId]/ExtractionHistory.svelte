<script lang="ts">
	import { createExtraction } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import { buttonClasses } from '#lib/components/button-classes.js';
	import Modal from '#lib/components/Modal.svelte';
	import OcrPreferenceFields from '#lib/components/OcrPreferenceFields.svelte';
	import { formatTimestamp, shortenId } from '#lib/format.js';
	import {
		ocrEngineLabels,
		ocrLanguageLabel,
		ocrPaddleModelLabels,
		ocrTessdataLabels,
	} from '#lib/ocr-labels.js';
	import type { OcrPreferences } from '#lib/types/ocr.js';
	import type { PageData } from './$types';

	interface Props {
		view: Extract<PageData['view'], { kind: 'extractions' }> | null;
		collectionId: string;
		documentId: string;
		readerHref: string;
		followDetailLink: (event: MouseEvent, href: string) => void;
	}

	let { view, collectionId, documentId, readerHref, followDetailLink }: Props =
		$props();
	let draft = $state<OcrPreferences | null>(null);
	let pending = $state(false);
	let actionError = $state<string | null>(null);

	$effect(() => {
		// Close the dialog when leaving the tab, without dropping a running job.
		if (view === null) draft = null;
	});

	function openReextract(preferences: OcrPreferences) {
		draft = preferences;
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

	async function run(preferences: OcrPreferences) {
		pending = true;
		actionError = null;
		try {
			await createExtraction(collectionId, documentId, preferences);
			closeReextract();
		} catch (error) {
			actionError = `Failed to re-extract document: ${describeError(error)}`;
		} finally {
			pending = false;
		}
	}
</script>

{#if view !== null}
	{@const { history, ocr } = view}
	<div class="space-y-3">
		<div class="flex flex-wrap items-center justify-between gap-2">
			<h3 class="font-medium text-neutral-800">Saved extractions</h3>
			{#if ocr.settings !== null}
				{@const { preferences } = ocr.settings}
				<Button
					variant="outline"
					size="sm"
					disabled={pending}
					onclick={() => openReextract(preferences)}
				>
					{pending && draft === null ? 'Re-extracting…' : 'Re-extract…'}
				</Button>
			{:else}
				<Button variant="outline" size="sm" disabled>Re-extract…</Button>
			{/if}
		</div>
		{#if ocr.settings === null}
			<Alert>Couldn’t load OCR preferences: {ocr.error}</Alert>
		{/if}
		{#if actionError && draft === null}<Alert>{actionError}</Alert>{/if}

		{#if history.entries === null}
			<Alert>Failed to load extraction history: {history.error}</Alert>
		{:else if history.entries.length === 0}
			<p class="text-sm text-neutral-600">No extractions yet.</p>
		{:else}
			<ol
				aria-label="Saved extractions"
				class="divide-y divide-neutral-200 border-y border-neutral-200 text-sm text-neutral-800"
			>
				{#each history.entries as entry (entry.revision)}
					{@const href = `${readerHref}?${new URLSearchParams({ rev: entry.revision })}`}
					<li class="flex flex-wrap items-start justify-between gap-3 py-3">
						<div class="space-y-1">
							<div class="flex flex-wrap items-baseline gap-x-2 gap-y-1">
								{#if entry.created_at !== null}
									<time class="font-medium" datetime={entry.created_at}>
										{formatTimestamp(entry.created_at)}
									</time>
								{:else}
									<span class="text-neutral-600">
										Extraction {shortenId(entry.revision)} · Date unavailable
									</span>
								{/if}
								{#if entry.current}<span
										class="rounded-sm bg-neutral-100 px-2 py-0.5 text-xs font-medium"
									>
										Main
									</span>{/if}
								{#if !entry.available}<span class="text-neutral-600">
										Not available on this device
									</span>{/if}
							</div>
							<p class="text-neutral-600">
								Requested OCR: {entry.ocr === null
									? 'Unavailable'
									: formatRecipe(entry.ocr)}
							</p>
						</div>
						{#if entry.available}
							<!-- eslint-disable svelte/no-navigation-without-resolve -->
							<a
								{href}
								class={buttonClasses('outline', 'sm')}
								onclick={(event) => followDetailLink(event, href)}
							>
								Open
							</a>
							<!-- eslint-enable svelte/no-navigation-without-resolve -->
						{:else}
							<Button variant="outline" size="sm" disabled>Open</Button>
						{/if}
					</li>
				{/each}
			</ol>
		{/if}
	</div>

	{#if ocr.settings !== null && draft !== null}
		{@const preferences = draft}
		<Modal title="Re-extract document" onClose={closeReextract}>
			<p class="text-sm text-neutral-600" role="status">
				{#if pending}
					You can close this dialog while re-extraction runs.
				{:else}
					These settings start with your saved OCR defaults. Changes apply only
					to this run. The new extraction won’t replace the main extraction.
				{/if}
			</p>
			<OcrPreferenceFields
				settings={ocr.settings}
				{preferences}
				disabled={pending}
				onEdit={(edited) => {
					draft = edited;
					actionError = null;
				}}
			/>
			{#if actionError}<Alert>{actionError}</Alert>{/if}
			{#snippet footer()}
				<Button variant="outline" onclick={closeReextract} autofocus>
					{pending ? 'Close' : 'Cancel'}
				</Button>
				<Button
					variant="solid"
					disabled={pending}
					onclick={() => run($state.snapshot(preferences))}
				>
					{pending ? 'Re-extracting…' : 'Re-extract'}
				</Button>
			{/snippet}
		</Modal>
	{/if}
{/if}
