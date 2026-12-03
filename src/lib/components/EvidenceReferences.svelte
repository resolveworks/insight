<script lang="ts">
	import { citationHref, figureHref } from '#lib/chat/citation-link.js';
	import { followSource } from '#lib/navigation/source-origin.js';
	import List from './List.svelte';
	import ListRow from './ListRow.svelte';
	import type { EvidenceRef } from '#lib/types/chat.js';

	interface Props {
		/** Evidence the tool returned, as the backend typed them. */
		evidence: EvidenceRef[];
	}

	let { evidence }: Props = $props();
</script>

{#if evidence.length > 0}
	<List>
		{#each evidence as reference, index (index)}
			{@const href =
				'figure' in reference
					? figureHref(reference.figure)
					: citationHref(reference.citation)}
			<ListRow
				{href}
				onlinkclick={(event) =>
					followSource(event, href, 'Back to conversation')}
			>
				<span class="text-sm text-neutral-800">
					{'figure' in reference
						? `Figure ${reference.figure.occurrence + 1}`
						: reference.citation.document_name}
				</span>
				{#if 'citation' in reference && reference.quote}
					<p
						class="mt-1 line-clamp-3 text-xs whitespace-pre-wrap text-neutral-500"
					>
						{reference.quote}
					</p>
				{/if}
			</ListRow>
		{/each}
	</List>
{/if}
