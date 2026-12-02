<script lang="ts">
	import Card from './Card.svelte';
	import SectionHeading from './SectionHeading.svelte';
	import type { Diagnostics } from '#lib/types/documents.js';

	interface Props {
		/** What the extractor reported about the evidence it produced. */
		diagnostics: Diagnostics;
	}

	let { diagnostics }: Props = $props();

	const METHOD: Record<string, string> = {
		native: 'The text comes from the file itself.',
		ocr: 'The text was read from images with OCR.',
		mixed: 'Some text comes from the file and some was read with OCR.',
	};

	const warnings = $derived(diagnostics.warnings ?? []);
	const ocrFailures = $derived(diagnostics.ocr_failures ?? []);
	const method = $derived(
		diagnostics.method != null ? (METHOD[diagnostics.method] ?? null) : null,
	);
</script>

{#if method || warnings.length > 0 || ocrFailures.length > 0}
	<Card>
		<SectionHeading title="How this text was produced" />
		{#if method}
			<p class="text-sm text-neutral-600">{method}</p>
		{/if}
		{#if warnings.length > 0}
			<ul class="mt-2 list-disc ps-5 text-sm text-neutral-600">
				{#each warnings as warning, index (index)}
					<li>
						{warning.message}
						<span class="text-neutral-400">({warning.source})</span>
					</li>
				{/each}
			</ul>
		{/if}
		{#if ocrFailures.length > 0}
			<p class="mt-3 text-sm font-medium text-neutral-800">Not read by OCR</p>
			<ul class="mt-1 list-disc ps-5 text-sm text-neutral-600">
				{#each ocrFailures as failure, index (index)}
					<li>
						Page {failure.page}:
						{failure.error}
						{failure.recovered ? '(content recovered another way)' : ''}
					</li>
				{/each}
			</ul>
		{/if}
	</Card>
{/if}
