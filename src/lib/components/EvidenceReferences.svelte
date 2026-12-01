<script lang="ts">
	import { resolve } from '$app/paths';
	import List from './List.svelte';
	import ListRow from './ListRow.svelte';
	import type { Citation, EvidenceRef } from '#lib/types/chat.js';

	interface Props {
		/** Passages the tool returned, as the backend typed them. */
		evidence: EvidenceRef[];
	}

	let { evidence }: Props = $props();

	/**
	 * The reader route for a citation. Collection, document, revision and byte
	 * range travel verbatim: the reader resolves the passage against those exact
	 * bytes, so nothing here derives a page or searches for the quote.
	 */
	function hrefFor(citation: Citation): string {
		const path = resolve(
			`collections/${encodeURIComponent(citation.collection_id)}/documents/${encodeURIComponent(citation.document_id)}`,
		);
		const range = new URLSearchParams({
			rev: citation.revision,
			start: String(citation.start_byte),
			end: String(citation.end_byte),
		});
		return `${path}?${range.toString()}`;
	}
</script>

{#if evidence.length > 0}
	<List>
		{#each evidence as reference, index (index)}
			<ListRow href={hrefFor(reference.citation)}>
				<span class="text-sm text-neutral-800">
					{reference.citation.document_name}
				</span>
				{#if reference.quote}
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
