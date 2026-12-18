<script lang="ts">
	import { createExtraction } from '#lib/api/document.js';
	import { getOcrSettings } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import Dropdown from '#lib/components/Dropdown.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import ReextractDialog from '#lib/components/ReextractDialog.svelte';
	import { formatTimestamp, shortenId } from '#lib/format.js';
	import {
		ocrEngineLabels,
		ocrLanguageLabel,
		ocrPaddleModelLabels,
		ocrTessdataLabels,
	} from '#lib/ocr-labels.js';
	import type {
		DocumentExtraction,
		ExtractionHistoryEntry,
	} from '#lib/types/documents.js';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';
	import type { PageData } from './$types';

	interface Props {
		history: NonNullable<PageData['history']>;
		extraction: DocumentExtraction | null;
		collectionId: string;
		documentId: string;
		readerHref: string;
		followDetailLink: (event: MouseEvent, href: string) => void;
	}

	let {
		history,
		extraction,
		collectionId,
		documentId,
		readerHref,
		followDetailLink,
	}: Props = $props();
	let reextractSettings = $state.raw<Promise<OcrSettings> | null>(null);
	let pending = $state(false);
	let actionError = $state<string | null>(null);

	function openReextract() {
		reextractSettings = getOcrSettings();
		actionError = null;
	}

	function closeReextract() {
		reextractSettings = null;
		actionError = null;
	}

	function formatRecipe(ocr: OcrPreferences): string {
		const parts = [ocrEngineLabels[ocr.engine]];
		if (ocr.languages.length > 0) {
			parts.push(ocr.languages.map(ocrLanguageLabel).join(', '));
		}
		if (ocr.engine !== 'paddleocr' && ocr.tessdata !== null) {
			parts.push(ocrTessdataLabels[ocr.tessdata]);
		}
		if (ocr.engine !== 'tesseract' && ocr.paddle_model !== null) {
			parts.push(ocrPaddleModelLabels[ocr.paddle_model]);
		}
		if (ocr.detect_page_orientation) parts.push('Detect page orientation');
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

{#snippet details(entry: ExtractionHistoryEntry, selected: boolean)}
	<span class="flex items-center gap-2 font-medium">
		<span class="w-4 shrink-0">
			{#if selected}<Icon name="check" />{/if}
		</span>
		{#if entry.created_at !== null}
			<time datetime={entry.created_at}>
				{formatTimestamp(entry.created_at)}
			</time>
		{:else}
			Extraction {shortenId(entry.revision)}
		{/if}
		{#if entry.current}<span
				class="ml-auto rounded bg-neutral-100 px-2 py-0.5 text-xs"
			>
				Main
			</span>{/if}
	</span>
	<span class="mt-0.5 block pl-6 text-xs text-neutral-500">
		{#if !entry.available}
			Not available on this device
		{:else if entry.ocr}
			<span class="sr-only">Requested OCR: </span>{formatRecipe(entry.ocr)}
		{:else}
			Requested OCR unavailable
		{/if}
	</span>
{/snippet}

<Dropdown>
	{#snippet trigger()}
		{#if extraction === null}
			Extractions
		{:else if extraction.revision === extraction.current_revision}
			Main extraction
		{:else}
			<span class="sr-only">Extraction from </span>{formatTimestamp(
				extraction.created_at,
			)}
		{/if}
	{/snippet}
	{#snippet children(close)}
		<div class="w-88 max-w-full">
			{#await history}
				<p class="p-3 text-neutral-600" role="status">Loading extractions…</p>
			{:then result}
				{#if result.entries === null}
					<Alert>Failed to load extraction history: {result.error}</Alert>
				{:else if result.entries.length === 0}
					<p class="p-3 text-neutral-600">No extractions yet.</p>
				{:else}
					<ol aria-label="Saved extractions">
						{#each result.entries as entry (entry.revision)}
							{@const selected = entry.revision === extraction?.revision}
							{@const href = entry.current
								? readerHref
								: `${readerHref}?${new URLSearchParams({ rev: entry.revision })}`}
							<li>
								{#if entry.available}
									<!-- readerHref is already resolved. -->
									<!-- eslint-disable svelte/no-navigation-without-resolve -->
									<a
										{href}
										aria-current={selected ? 'true' : undefined}
										class="block rounded-md px-3 py-2 hover:bg-neutral-100 focus-visible:focus-ring"
										onclick={(event) => {
											followDetailLink(event, href);
											close();
										}}
									>
										{@render details(entry, selected)}
									</a>
									<!-- eslint-enable svelte/no-navigation-without-resolve -->
								{:else}
									<button
										type="button"
										class="w-full cursor-not-allowed px-3 py-2 text-left text-neutral-500"
										disabled
									>
										{@render details(entry, selected)}
									</button>
								{/if}
							</li>
						{/each}
					</ol>
				{/if}
			{/await}
			<hr class="my-1 border-neutral-200" />
			<Button
				variant="ghost"
				size="sm"
				fullWidth
				disabled={pending}
				onclick={() => {
					close();
					openReextract();
				}}
			>
				<Icon name="plus" />
				<span class="flex-1 text-left">
					{pending ? 'Re-extracting…' : 'Re-extract…'}
				</span>
			</Button>
		</div>
	{/snippet}
</Dropdown>

{#if reextractSettings !== null}
	<ReextractDialog
		title="Re-extract document"
		settings={reextractSettings}
		{pending}
		error={actionError}
		onEdit={() => (actionError = null)}
		onConfirm={run}
		onClose={closeReextract}
	/>
{:else if pending}
	<span class="text-sm text-neutral-500" role="status">Re-extracting…</span>
{:else if actionError}
	<Alert>{actionError}</Alert>
{/if}
