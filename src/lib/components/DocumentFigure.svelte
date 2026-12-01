<script lang="ts">
	import { untrack } from 'svelte';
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

	/** The figure this component shows, as the document addresses it. */
	const identity = $derived(
		`${collectionId}/${documentId}/${revision}/${figure.occurrence}`,
	);

	/** The object URL of the bytes on screen, and the figure it belongs to. */
	let source = $state<{ identity: string; url: string } | null>(null);
	/** The figure whose bytes are being read right now, if any. */
	let pending = $state<string | null>(null);
	/** What the last read of a figure failed with. */
	let failed = $state<{ identity: string; message: string } | null>(null);

	/** The bytes that belong to the figure on screen now. */
	const shown = $derived(
		source !== null && source.identity === identity ? source.url : null,
	);
	const loading = $derived(pending === identity);
	const message = $derived(
		failed !== null && failed.identity === identity ? failed.message : null,
	);

	/**
	 * Every read gets a token and the reader leaving ends this component, so a
	 * response for a figure that is no longer on screen, or for a page that is
	 * gone, allocates nothing and writes nothing.
	 */
	let attempt = 0;
	let live = true;
	/** The figure the cleanup below belongs to; showing another one resets it. */
	let watched: string | null = null;

	function release() {
		untrack(() => {
			if (source === null) return;
			URL.revokeObjectURL(source.url);
			source = null;
		});
	}

	// The bytes on screen belong to the figure on screen: another figure,
	// revision or document drops them, abandons a read still in flight and
	// forgets its outcome. The transport is on demand, never a document cache.
	$effect(() => {
		if (watched === identity) return;
		watched = identity;
		attempt += 1;
		pending = null;
		failed = null;
		release();
	});

	// Nothing outlives the reader: no object URL and no response that would
	// become one after the page is gone.
	$effect(() => {
		return () => {
			live = false;
			attempt += 1;
			release();
		};
	});

	async function show() {
		const wanted = identity;
		const mime = figure.mime;
		release();
		failed = null;
		pending = wanted;
		const token = ++attempt;
		try {
			const bytes = await getDocumentFigure(
				collectionId,
				documentId,
				revision,
				figure.occurrence,
			);
			// The reader moved on while the bytes were in flight, or left: the
			// response is dropped instead of becoming an object URL nobody owns.
			if (!live || token !== attempt || identity !== wanted) return;
			source = {
				identity: wanted,
				url: URL.createObjectURL(new Blob([bytes], { type: mime })),
			};
			pending = null;
		} catch (e) {
			if (!live || token !== attempt || identity !== wanted) return;
			pending = null;
			failed = { identity: wanted, message: figureErrorMessage(e) };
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
	{#if shown !== null}
		<img
			src={shown}
			alt={`Figure ${figure.occurrence + 1}`}
			class="max-h-96 w-fit rounded border border-neutral-200"
		/>
	{:else}
		<Button variant="outline" size="sm" disabled={loading} onclick={show}>
			{loading ? 'Loading figure…' : `Show figure ${figure.occurrence + 1}`}
		</Button>
	{/if}
	{#if message}
		<p class="text-sm text-neutral-600" role="alert">{message}</p>
	{/if}
</figure>
