<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import ButtonLink from '#lib/components/ButtonLink.svelte';
	import DocumentDiagnostics from '#lib/components/DocumentDiagnostics.svelte';
	import DocumentFigure from '#lib/components/DocumentFigure.svelte';
	import DocumentPassage from '#lib/components/DocumentPassage.svelte';
	import DocumentSearch from '#lib/components/DocumentSearch.svelte';
	import DocumentUnits from '#lib/components/DocumentUnits.svelte';
	import EmptyState from '#lib/components/EmptyState.svelte';
	import Icon from '#lib/components/Icon.svelte';
	import Page from '#lib/components/Page.svelte';
	import SectionHeading from '#lib/components/SectionHeading.svelte';
	import {
		openDocumentOriginal,
		processPending,
		retryExtraction,
	} from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import {
		describeReaderFailure,
		unitNoun,
	} from '#lib/components/document-reader.js';
	import { formatTimestamp } from '#lib/format.js';
	import { WINDOW_BYTES } from './reader-request.js';
	import type { PageProps } from './$types';

	let { data, params }: PageProps = $props();

	let openingOriginal = $state(false);
	let originalError = $state<string | null>(null);
	let pendingAction = $state<'retry' | 'process' | null>(null);
	let actionError = $state<string | null>(null);

	/** How many window starts one visit remembers before the oldest is dropped. */
	const TRAIL_LIMIT = 32;

	/**
	 * Window starts this visit came from, with the evidence they belong to, so
	 * "previous" never invents an offset and an offset from another document,
	 * revision or view is never applied to the text on screen.
	 */
	let trail = $state<{ scope: string; starts: number[] }>({
		scope: '',
		starts: [],
	});

	const collectionId = $derived(params.collectionId);
	const documentId = $derived(params.documentId);
	const summary = $derived(data.summary);
	const status = $derived(summary.status);
	const trashed = $derived(
		summary.membership?.state === 'trashed' ? summary.membership : null,
	);
	const units = $derived(
		status.status === 'ready' ? (status.units ?? null) : null,
	);
	const request = $derived(data.request);
	const outline = $derived(data.outline);
	const passage = $derived(data.passage);
	const matches = $derived(data.matches ?? []);
	const outlinedRevision = $derived(outline?.revision ?? '');
	/** The evidence and view the remembered window starts belong to. */
	const trailScope = $derived(
		[
			collectionId,
			documentId,
			outlinedRevision,
			request.kind === 'citation' ? request.revision : '',
		].join('/'),
	);
	const starts = $derived(trail.scope === trailScope ? trail.starts : []);
	const findQuery = $derived(request.kind === 'find' ? request.query : '');
	const activeMatch = $derived(
		matches.length === 0
			? 0
			: Math.min(request.kind === 'find' ? request.match : 1, matches.length) -
					1,
	);
	const shownMatch = $derived(matches[activeMatch] ?? null);
	const outlineProblem = $derived(
		data.outlineError === null
			? null
			: describeReaderFailure(data.outlineError),
	);
	const passageProblem = $derived(
		data.passageError === null
			? null
			: {
					code: data.passageError.code,
					...describeReaderFailure(
						data.passageError,
						request.kind === 'citation' ? 'citation' : 'window',
					),
				},
	);
	const findProblem = $derived(
		data.findError === null ? null : describeReaderFailure(data.findError),
	);

	/** The same page without some of the URL's state. */
	function readerUrl(removed: string[]): string {
		const url = new URL(page.url.href);
		for (const key of removed) url.searchParams.delete(key);
		return `${url.pathname}${url.search}`;
	}

	/** The current text, from the start: no revision, no range, no match. */
	const currentTextUrl = $derived(readerUrl(['rev', 'start', 'end', 'match']));

	/**
	 * Navigate the reader. The load owns which passage is on screen, so a new
	 * window or match is a real navigation: the URL is the only place that state
	 * lives, and the load reads it back.
	 */
	function navigate(mutate: (url: URL) => void) {
		const url = new URL(page.url.href);
		mutate(url);
		// The current route with different query state; resolve() cannot type a runtime query.
		// eslint-disable-next-line svelte/no-navigation-without-resolve
		void goto(url, { replace: true, reset: false });
	}

	/** A window can step back to a start the reader itself was shown. */
	const canGoBack = $derived(
		starts.length > 0 ||
			(passage !== null &&
				passage.citation.start_byte > 0 &&
				passage.citation.start_byte <= WINDOW_BYTES),
	);

	function goForward() {
		const shown = passage;
		if (shown === null) return;
		const next = [...starts, shown.citation.start_byte];
		trail = {
			scope: trailScope,
			starts: next.slice(-TRAIL_LIMIT),
		};
		navigate((url) => {
			url.searchParams.set('start', String(shown.citation.end_byte));
		});
	}

	function goBack() {
		// The start of the document, or the last window start this visit was shown
		// for this document's current evidence.
		const target = starts.length === 0 ? 0 : starts[starts.length - 1];
		if (starts.length > 0) {
			trail = { scope: trailScope, starts: starts.slice(0, -1) };
		}
		navigate((url) => {
			url.searchParams.set('start', String(target));
		});
	}

	function find(value: string) {
		navigate((url) => {
			url.searchParams.set('find', value);
			url.searchParams.delete('match');
		});
	}

	function clearFind() {
		navigate((url) => {
			url.searchParams.delete('find');
			url.searchParams.delete('match');
		});
	}

	function moveMatch(step: number) {
		const next = activeMatch + step;
		if (next < 0 || next >= matches.length) return;
		navigate((url) => {
			url.searchParams.set('match', String(next + 1));
		});
	}

	async function openOriginal() {
		openingOriginal = true;
		originalError = null;
		try {
			await openDocumentOriginal(collectionId, documentId);
		} catch (e) {
			originalError = `Failed to open original: ${describeError(e)}`;
		} finally {
			openingOriginal = false;
		}
	}

	async function retryDocument() {
		pendingAction = 'retry';
		actionError = null;
		try {
			await retryExtraction(collectionId, documentId);
		} catch (e) {
			actionError = `Failed to retry the extraction: ${describeError(e)}`;
		} finally {
			pendingAction = null;
		}
	}

	async function processDocument() {
		pendingAction = 'process';
		actionError = null;
		try {
			await processPending(collectionId, documentId);
		} catch (e) {
			actionError = `Failed to process this document: ${describeError(e)}`;
		} finally {
			pendingAction = null;
		}
	}
</script>

{#snippet readFromStartAction()}
	<ButtonLink href={currentTextUrl} variant="outline" size="sm">
		Read from the start
	</ButtonLink>
{/snippet}

{#snippet openCurrentAction()}
	<ButtonLink href={currentTextUrl} variant="outline" size="sm">
		Open the current text
	</ButtonLink>
{/snippet}

{#snippet processAction()}
	<Button
		variant="outline"
		size="sm"
		disabled={pendingAction !== null}
		onclick={processDocument}
	>
		{pendingAction === 'process' ? 'Processing…' : 'Process document'}
	</Button>
{/snippet}

{#snippet retryAction()}
	<Button
		variant="outline"
		size="sm"
		disabled={pendingAction !== null}
		onclick={retryDocument}
	>
		{pendingAction === 'retry' ? 'Retrying…' : 'Retry extraction'}
	</Button>
{/snippet}

<Page measure="prose">
	<div>
		<div class="flex flex-wrap items-center gap-2">
			<ButtonLink
				href={resolve(`collections/${collectionId}/documents`)}
				variant="outline"
				size="sm"
			>
				<Icon name="arrow-left" size="sm" />
				Back to documents
			</ButtonLink>
			{#if trashed === null}
				<Button
					variant="outline"
					size="sm"
					disabled={openingOriginal}
					onclick={openOriginal}
				>
					Open original
				</Button>
			{/if}
		</div>
		<h2 class="truncate text-xl font-semibold text-neutral-800">
			{summary.name ?? summary.id}
		</h2>
		<div
			class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-sm text-neutral-500"
		>
			{#if units !== null}
				<span>{units.total} {unitNoun(units.kind, units.total)}</span>
				<span aria-hidden="true">·</span>
			{/if}
			{#if summary.imported_at !== null}
				<span>Added {formatTimestamp(summary.imported_at)}</span>
			{/if}
			{#if summary.imported_by !== null}
				{#if summary.imported_at !== null}
					<span aria-hidden="true">·</span>
				{/if}
				<span>{summary.imported_by}</span>
			{/if}
		</div>
	</div>

	{#if originalError}
		<Alert>{originalError}</Alert>
	{/if}
	{#if actionError}
		<Alert>{actionError}</Alert>
	{/if}

	{#if trashed !== null}
		<Alert>
			<p class="font-medium">This document is in the trash</p>
			<p>
				Trashed by {trashed.by} on {formatTimestamp(trashed.at)}. Restore it
				from the documents list to read it again.
			</p>
		</Alert>
	{:else if request.kind === 'invalid'}
		<Alert variant="warning" action={readFromStartAction}>
			<p class="font-medium">This link does not point at readable text</p>
			<p>{request.message}</p>
		</Alert>
	{:else if status.status === 'waiting_for_content'}
		<Alert variant="warning">
			<p class="font-medium">Waiting for content</p>
			<p>
				This document is known to the collection, but what it needs to be read —
				its membership, its original or its extraction — has not arrived from
				your peers yet. It will be readable as that content downloads.
			</p>
		</Alert>
	{:else if status.status === 'waiting_for_evidence'}
		<Alert variant="warning">
			<p class="font-medium">Waiting for content</p>
			<p>The text and figures have not downloaded yet.</p>
		</Alert>
	{:else if status.status === 'pending'}
		<Alert variant="warning" action={processAction}>
			<p class="font-medium">Not extracted yet</p>
			<p>
				This original has no extraction. Processing it reads the stored original
				on this machine.
			</p>
		</Alert>
	{:else if status.status === 'failed'}
		<Alert action={retryAction}>
			<p class="font-medium">Extraction failed ({status.kind})</p>
			<p>{status.message}</p>
		</Alert>
	{:else if outlineProblem !== null}
		<Alert>
			<p class="font-medium">{outlineProblem.title}</p>
			<p>{outlineProblem.message}</p>
		</Alert>
	{:else if outline !== null}
		{@const details = outline}
		{#if details.partially_indexed === true}
			<Alert variant="warning">
				<p class="font-medium">Search covers only part of this document</p>
				<p>
					Its search index stops before the end of the text. Finding a phrase
					here still reads the whole document.
				</p>
			</Alert>
		{/if}

		{#if details.text_bytes === 0}
			<Alert variant="warning">
				<p class="font-medium">No extractable text</p>
				<p>
					The extractor returned no text for this document. The original is
					still available.
				</p>
			</Alert>
		{:else}
			<DocumentSearch
				query={findQuery}
				{matches}
				{activeMatch}
				limit={data.findLimit}
				error={findProblem?.message ?? null}
				onfind={find}
				onprevious={() => moveMatch(-1)}
				onnext={() => moveMatch(1)}
				onclear={clearFind}
			/>

			{#if request.kind !== 'find' && passageProblem !== null}
				<Alert
					variant={passageProblem.code === 'stale_revision'
						? 'warning'
						: 'error'}
					action={passageProblem.code === 'stale_revision'
						? openCurrentAction
						: readFromStartAction}
				>
					<p class="font-medium">{passageProblem.title}</p>
					<p>{passageProblem.message}</p>
				</Alert>
			{:else if request.kind === 'find'}
				{#if findProblem === null}
					{#if shownMatch !== null}
						<DocumentPassage
							passage={shownMatch}
							title={`Match ${activeMatch + 1} of ${matches.length}`}
						/>
					{:else}
						<EmptyState
							title="No matches"
							description="Finding searches the whole document, literally."
						/>
					{/if}
				{/if}
			{:else if passage !== null}
				{#if request.kind === 'citation'}
					<DocumentPassage {passage} title="Cited passage" />
				{:else}
					<div class="flex flex-wrap items-center justify-between gap-2">
						<Button
							variant="outline"
							size="sm"
							disabled={!canGoBack}
							onclick={goBack}
						>
							Previous part
						</Button>
						<span class="text-sm text-neutral-500">
							Bytes {passage.citation.start_byte}–{passage.citation.end_byte} of
							{passage.total_bytes}
						</span>
						<Button
							variant="outline"
							size="sm"
							disabled={!passage.has_more_after}
							onclick={goForward}
						>
							Next part
						</Button>
					</div>
					<DocumentPassage {passage} />
					{#if !canGoBack && passage.citation.start_byte > 0}
						<ButtonLink href={currentTextUrl} variant="outline" size="sm">
							Read from the start
						</ButtonLink>
					{/if}
				{/if}
			{/if}
		{/if}

		{#if details.figures.length > 0}
			<section class="flex flex-col gap-2">
				<SectionHeading title="Figures" />
				<div class="grid gap-3 sm:grid-cols-2">
					{#each details.figures as figure (figure.occurrence)}
						<DocumentFigure
							{collectionId}
							{documentId}
							revision={details.revision}
							{figure}
							units={details.units ?? null}
						/>
					{/each}
				</div>
			</section>
		{/if}

		{#if details.units != null}
			<DocumentUnits units={details.units} locations={details.locations} />
		{/if}

		<DocumentDiagnostics
			diagnostics={details.diagnostics}
			units={details.units ?? null}
		/>
	{/if}
</Page>
