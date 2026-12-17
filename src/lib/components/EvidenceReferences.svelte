<script lang="ts">
	import { citationHref } from '#lib/chat/citation-link.js';
	import type { PassageRef, SearchPreview } from '#lib/types/chat.js';

	interface Props {
		evidence: (PassageRef | SearchPreview)[];
	}

	let { evidence }: Props = $props();
</script>

{#if evidence.length}
	<ul>
		{#each evidence as reference, index (index)}
			<li>
				<!-- eslint-disable svelte/no-navigation-without-resolve -- citationHref resolves the research route -->
				<a
					href={citationHref(reference.citation)}
					class="flex items-center rounded-sm py-1 text-sm text-neutral-700 hover:bg-neutral-100 hover:text-neutral-950 focus-visible:focus-ring"
				>
					{#if 'match_count' in reference}
						<span class="truncate" title={reference.citation.document_name}>
							{reference.citation.document_name}
						</span>
						<span
							class="ms-auto shrink-0 ps-2 text-xs text-neutral-600 tabular-nums"
						>
							{#if reference.partially_indexed}Partial ·
							{/if}
							{reference.match_count === 0
								? 'Filename match'
								: `${reference.match_count} ${reference.match_count === 1 ? 'match' : 'matches'}`}
						</span>
					{:else if reference.segments.some((segment) => segment.highlight)}
						<!-- Keep the actual match in view. Clip leading context from the left. -->
						{#each reference.segments as segment, i (i)}
							{#if segment.highlight}
								<mark
									class="max-w-full shrink-0 truncate bg-amber-100 text-neutral-900"
								>
									{segment.text}
								</mark>
							{:else if i === 0}
								<span dir="rtl" class="truncate">
									<bdi>
										{segment.text.replace(/\s+/g, ' ').replace(/ $/, '\u00a0')}
									</bdi>
								</span>
							{:else}
								<span class="truncate whitespace-pre">
									{segment.text.replace(/\s+/g, ' ')}
								</span>
							{/if}
						{/each}
					{:else}
						<span class="truncate">
							{reference.segments[0].text.trim().split('\n', 1)[0] ||
								'Empty passage'}
						</span>
					{/if}
				</a>
				<!-- eslint-enable svelte/no-navigation-without-resolve -->
			</li>
		{/each}
	</ul>
{/if}
