<script lang="ts">
	import Card from './Card.svelte';
	import SectionHeading from './SectionHeading.svelte';
	import { unitLabel, unitNoun } from './document-reader.js';
	import type { DocumentOutline, UnitSet } from '#lib/types/documents.js';

	type Location = DocumentOutline['locations'][number];

	interface Props {
		/** What the extractor says the document's units are. */
		units: UnitSet;
		/** The units that kept a text range, in unit order. */
		locations: Location[];
	}

	let { units, locations }: Props = $props();

	/** Most unit labels one card lists before summarising the rest. */
	const SHOWN = 24;

	const shown = $derived(locations.slice(0, SHOWN));
	const remaining = $derived(Math.max(0, locations.length - shown.length));
</script>

<Card>
	<SectionHeading title="Structure" />
	<p class="text-sm text-neutral-600">
		{units.total}
		{unitNoun(units.kind, units.total)}
		{#if locations.length > 0 && locations.length < units.total}
			· {locations.length} with extracted text
		{/if}
	</p>
	{#if shown.length > 0}
		<ul class="mt-2 flex flex-wrap gap-1.5">
			{#each shown as location (location.number)}
				<li
					class="rounded border border-neutral-200 px-1.5 py-0.5 text-xs text-neutral-600"
				>
					{unitLabel(units.kind, location)}
				</li>
			{/each}
			{#if remaining > 0}
				<li class="px-1.5 py-0.5 text-xs text-neutral-500">
					and {remaining} more
				</li>
			{/if}
		</ul>
	{/if}
</Card>
