<script lang="ts">
	import Disclosure from './Disclosure.svelte';
	import Icon from './Icon.svelte';
	import LoadingSpinner from './LoadingSpinner.svelte';
	import EvidenceReferences from './EvidenceReferences.svelte';
	import type { ActivityStep } from '#lib/chat/activity.js';
	import { citationHref, figureHref } from '#lib/chat/citation-link.js';
	import type { SearchCoverage } from '#lib/types/files.js';

	let { step }: { step: ActivityStep } = $props();
</script>

{#snippet coverageNote(coverage: SearchCoverage)}
	{#if coverage.catalog !== 'ready' || coverage.evidence !== 'ready' || coverage.waiting || coverage.unnamed || coverage.partial}
		<p class="text-sm text-amber-800">
			{coverage.catalog === 'incomplete'
				? 'Search results may have been incomplete or out of date.'
				: 'Search coverage was incomplete.'}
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
{:else if step.outcome.kind === 'failed'}
	<div class="flex items-center gap-2 py-1 text-sm text-red-800">
		<Icon name="warning" size="xs" label="Failed" />
		<span class="min-w-0 wrap-anywhere">{step.label}</span>
	</div>
	<p class="ps-6 text-sm wrap-anywhere whitespace-pre-wrap text-red-800">
		{step.outcome.message}
	</p>
{:else}
	{@const outcome = step.outcome}
	{@const direct =
		outcome.kind === 'figure' ||
		(outcome.kind === 'read' && outcome.passages.length === 1)}
	{#snippet label()}
		<span class="min-w-0 wrap-anywhere">{step.label}</span>
		{#if step.hint}
			<span
				class="ms-auto max-w-1/2 shrink-0 text-end text-xs text-neutral-600 tabular-nums"
			>
				{step.hint}
			</span>
		{/if}
	{/snippet}
	{#if direct}
		<!-- eslint-disable svelte/no-navigation-without-resolve -- source links resolve the research route -->
		<a
			href={outcome.kind === 'figure'
				? figureHref(outcome.figure)
				: citationHref(outcome.passages[0].citation)}
			class="flex items-center gap-2 rounded-sm py-1 ps-6 text-sm text-neutral-700 hover:bg-neutral-100 hover:text-neutral-950 focus-visible:focus-ring"
		>
			{@render label()}
		</a>
		<!-- eslint-enable svelte/no-navigation-without-resolve -->
	{:else if outcome.kind === 'read'}
		<Disclosure summary={label}>
			<EvidenceReferences evidence={outcome.passages} />
		</Disclosure>
	{:else}
		{@const results =
			outcome.kind === 'browse'
				? outcome.files
				: outcome.kind === 'search'
					? outcome.hits
					: outcome.passages}
		{#snippet notes()}
			{@render coverageNote(outcome.coverage)}
			{#if outcome.kind === 'find' && outcome.partially_indexed}
				<p>Only part of this file was indexed.</p>
			{/if}
			{#if step.offset > 0}
				<p>
					{outcome.kind === 'search'
						? 'Ranked files skipped'
						: outcome.kind === 'browse'
							? 'Documents skipped'
							: 'Matches skipped'}: {step.offset}
				</p>
			{/if}
		{/snippet}
		{#if results.length === 0}
			<div class="flex items-center gap-2 py-1 ps-6 text-sm text-neutral-700">
				{@render label()}
			</div>
			<div class="ps-6 text-sm text-neutral-600">{@render notes()}</div>
		{:else}
			<Disclosure summary={label}>
				<div class="text-sm text-neutral-600">
					{@render notes()}
					{#if outcome.kind === 'browse'}
						<ul>
							{#each outcome.files as file (file.id)}
								<li class="truncate py-1" title={file.name ?? undefined}>
									{file.name ?? 'Waiting for filename'}
								</li>
							{/each}
						</ul>
						{#if outcome.next_offset !== null}
							<p>More documents were available.</p>
						{/if}
					{:else}
						<EvidenceReferences
							evidence={outcome.kind === 'search'
								? outcome.hits
								: outcome.passages}
						/>
						{#if outcome.more}
							<p>
								More {outcome.kind === 'search' ? 'files' : 'matches'} were available.
							</p>
						{/if}
					{/if}
				</div>
			</Disclosure>
		{/if}
	{/if}
{/if}
