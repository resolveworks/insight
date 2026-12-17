<script lang="ts">
	import { citationHref } from '#lib/chat/citation-link.js';
	import List from './List.svelte';
	import ListRow from './ListRow.svelte';
	import type { PassageRef, SearchPreview } from '#lib/types/chat.js';

	interface Props {
		evidence: (PassageRef | SearchPreview)[];
	}

	let { evidence }: Props = $props();
</script>

{#if evidence.length > 0}
	<List>
		{#each evidence as reference, index (index)}
			<ListRow href={citationHref(reference.citation)}>
				<span class="text-sm font-medium wrap-anywhere text-neutral-800">
					{reference.citation.document_name}
				</span>
				{#if 'match_count' in reference}
					<span class="text-xs text-neutral-600">
						{reference.match_count === 0
							? 'Filename match'
							: `${reference.match_count} keyword ${reference.match_count === 1 ? 'match' : 'matches'}`}{reference.partially_indexed
							? ' · Partial search coverage'
							: ''}
					</span>
				{/if}
				{#if reference.segments.length}
					<p
						class="mt-1 text-sm leading-relaxed wrap-anywhere whitespace-pre-wrap text-neutral-700"
					>
						{#each reference.segments as segment, i (i)}{#if segment.highlight}<mark
									class="bg-amber-100 text-neutral-900"
								>
									{segment.text}
								</mark>{:else}{segment.text}{/if}{/each}
					</p>
				{/if}
			</ListRow>
		{/each}
	</List>
{/if}
