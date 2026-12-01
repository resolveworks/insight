<script lang="ts">
	import Button from './Button.svelte';
	import { getDocumentFigure } from '#lib/api/document.js';
	import { figureErrorMessage, unitLabel } from './document-reader.js';
	import type { FigureHandle, UnitSet } from '#lib/types/documents.js';

	interface Props {
		collectionId: string;
		documentId: string;
		/** The revision the handle belongs to; the backend refuses other evidence. */
		revision: string;
		figure: FigureHandle;
		/** The document's units, so a located figure names its unit honestly. */
		units: UnitSet | null;
	}

	let { collectionId, documentId, revision, figure, units }: Props = $props();

	/** The object URL of the bytes on screen, once the reader asked for them. */
	let source = $state<string | null>(null);
	/** Which figure `source` belongs to. */
	let loadedFor = $state<string | null>(null);
	let loading = $state(false);
	let error = $state<string | null>(null);

	const identity = $derived(
		`${collectionId}/${documentId}/${revision}/${figure.occurrence}`,
	);

	function release() {
		if (source === null) return;
		URL.revokeObjectURL(source);
		source = null;
	}

	// A different figure, revision or document drops the bytes that were on
	// screen; the transport is on demand, never a document-level cache.
	$effect(() => {
		if (loadedFor !== null && loadedFor !== identity) {
			loadedFor = null;
			release();
		}
	});

	$effect(() => {
		return () => release();
	});

	async function show() {
		release();
		loadedFor = null;
		error = null;
		loading = true;
		const requested = identity;
		try {
			const bytes = await getDocumentFigure(
				collectionId,
				documentId,
				revision,
				figure.occurrence,
			);
			// The page moved to another figure while the bytes were in flight.
			if (requested !== identity) return;
			source = URL.createObjectURL(new Blob([bytes], { type: figure.mime }));
			loadedFor = identity;
		} catch (e) {
			if (requested !== identity) return;
			error = figureErrorMessage(e);
		} finally {
			if (requested === identity) loading = false;
		}
	}
</script>

<figure
	class="flex flex-col gap-2 rounded-lg border border-neutral-200 bg-white p-4"
>
	<figcaption class="text-xs text-neutral-500">
		Figure {figure.occurrence + 1} · {figure.mime}
		{#if figure.unit != null}
			· {unitLabel(units?.kind, { number: figure.unit })}
		{/if}
	</figcaption>
	{#if source !== null}
		<img
			src={source}
			alt={`Figure ${figure.occurrence + 1}`}
			class="max-h-96 w-fit rounded border border-neutral-200"
		/>
	{:else}
		<Button variant="outline" size="sm" disabled={loading} onclick={show}>
			{loading ? 'Loading figure…' : `Show figure ${figure.occurrence + 1}`}
		</Button>
	{/if}
	{#if error}
		<p class="text-sm text-neutral-600" role="alert">{error}</p>
	{/if}
</figure>
