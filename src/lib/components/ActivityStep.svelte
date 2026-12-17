<script lang="ts">
	import Disclosure from './Disclosure.svelte';
	import Icon from './Icon.svelte';
	import List from './List.svelte';
	import ListRow from './ListRow.svelte';
	import LoadingSpinner from './LoadingSpinner.svelte';
	import EvidenceReferences from './EvidenceReferences.svelte';
	import type { ActivityStep } from '#lib/chat/activity.js';
	import { figureHref } from '#lib/chat/citation-link.js';
	import type { SearchCoverage } from '#lib/types/documents.js';

	let { step }: { step: ActivityStep } = $props();
</script>

{#snippet coverageNote(coverage: SearchCoverage)}
	{#if coverage.catalog !== 'ready' || coverage.evidence !== 'ready' || coverage.waiting || coverage.unnamed || coverage.partial}
		<p class="text-sm text-amber-800">
			Search coverage was incomplete.
			{#if coverage.unnamed}Awaiting filenames: {coverage.unnamed}.{/if}
			{#if coverage.waiting}Awaiting content: {coverage.waiting}.{/if}
			{#if coverage.partial}Partially indexed: {coverage.partial}.{/if}
		</p>
	{/if}
{/snippet}

{#if step.kind === 'reasoning'}
	{#if step.streaming || step.text.trim()}
		<Disclosure variant="inline">
			{#snippet summary()}
				{#if step.streaming}
					<LoadingSpinner size="xs" ariaLabel="Reasoning" />
					<span>Reasoning…</span>
				{:else}
					<span>Reasoned</span>
				{/if}
			{/snippet}
			<p
				class="text-base leading-relaxed wrap-anywhere whitespace-pre-wrap text-neutral-600"
			>
				{step.text}
			</p>
		</Disclosure>
	{/if}
{:else if step.outcome.kind === 'pending'}
	<div class="flex items-center gap-2 py-1 text-sm text-neutral-600">
		<LoadingSpinner size="xs" ariaLabel="Running" />
		<span class="wrap-anywhere">{step.label}…</span>
	</div>
{:else}
	{@const outcome = step.outcome}
	<Disclosure open={outcome.kind === 'failed'}>
		{#snippet summary()}
			{#if outcome.kind === 'failed'}
				<Icon name="warning" size="xs" label="Failed" />
			{/if}
			<span class="min-w-0 wrap-anywhere">{step.label}</span>
			{#if step.hint}
				<span
					class="ms-auto max-w-1/2 shrink-0 text-end text-xs text-neutral-600 tabular-nums"
				>
					{step.hint}
				</span>
			{/if}
		{/snippet}
		<div class="flex flex-col gap-2 text-sm wrap-anywhere text-neutral-600">
			{#if outcome.kind === 'failed'}
				<p class="whitespace-pre-wrap text-red-800">{outcome.message}</p>
			{:else if outcome.kind === 'figure'}
				<p>
					{outcome.image_supplied
						? 'The agent received this image.'
						: 'The agent received a description, not the image.'}
				</p>
				<List>
					<ListRow href={figureHref(outcome.figure)}>
						Figure {outcome.figure.occurrence + 1}
					</ListRow>
				</List>
			{:else if outcome.kind === 'list'}
				{@render coverageNote(outcome.coverage)}
				<ul class="space-y-1">
					{#each outcome.documents as doc (doc.id)}
						<li class="flex justify-between gap-2">
							<span>{doc.name ?? 'Waiting for filename'}</span>
							<span class="text-end">
								{doc.status.status !== 'ready'
									? 'Waiting for content'
									: doc.partially_indexed
										? 'Partial search coverage'
										: 'Ready'}
							</span>
						</li>
					{:else}
						<li>No documents returned.</li>
					{/each}
				</ul>
			{:else if outcome.kind === 'read'}
				<EvidenceReferences evidence={outcome.passages} />
			{:else}
				{@const search = outcome.kind === 'search'}
				{@const evidence = search ? outcome.hits : outcome.passages}
				{@render coverageNote(outcome.coverage)}
				{#if outcome.kind === 'find' && outcome.partially_indexed}
					<p>Only part of this document was indexed.</p>
				{/if}
				{#if step.offset > 0}
					<p>
						{search ? 'Ranked documents skipped' : 'Matches skipped'}: {step.offset}
					</p>
				{/if}
				{#if evidence.length === 0}
					<p>{search ? 'No documents returned.' : 'No matches returned.'}</p>
				{/if}
				<EvidenceReferences {evidence} />
				{#if outcome.more}
					<p>More {search ? 'documents' : 'matches'} were available.</p>
				{/if}
			{/if}
		</div>
	</Disclosure>
{/if}
