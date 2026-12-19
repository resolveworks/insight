<script lang="ts">
	import { renderChatMarkdown } from '#lib/chat/markdown.js';
	import type { AnswerCitation } from '#lib/types/chat.js';

	type Props = {
		content: string;
		citations: AnswerCitation[];
		citationOffset: number;
	};

	let { content, citations, citationOffset }: Props = $props();
	const html = $derived(renderChatMarkdown(content, citations, citationOffset));
</script>

<div class="markdown">
	<!-- eslint-disable-next-line svelte/no-at-html-tags -- isolated renderer escapes raw HTML, URLs and evidence -->
	{@html html}
</div>

<style>
	.markdown {
		overflow-wrap: anywhere;
	}

	.markdown > :global(:first-child) {
		margin-block-start: 0;
	}
	.markdown > :global(:last-child) {
		margin-block-end: 0;
	}

	.markdown :global(p) {
		margin-block: 0.875em;
		text-wrap: pretty;
	}

	.markdown :global(strong) {
		font-weight: 600;
	}
	.markdown :global(em) {
		font-style: italic;
	}

	/* Prose headings: a model-emitted document heading should not
	   overpower the answer it belongs to. */
	.markdown :global(h1),
	.markdown :global(h2),
	.markdown :global(h3),
	.markdown :global(h4),
	.markdown :global(h5),
	.markdown :global(h6) {
		font-weight: 600;
		line-height: 1.3;
		margin-block: 1.5rem 0.5rem;
		text-wrap: balance;
	}
	.markdown :global(h1) {
		font-size: 1.25em;
	}
	.markdown :global(h2) {
		font-size: 1.125em;
	}

	/* Tailwind's preflight strips list markers; restore them. */
	.markdown :global(ul),
	.markdown :global(ol) {
		margin: 0.75em 0;
		padding-inline-start: 1.375em;
	}
	.markdown :global(ul) {
		list-style: disc;
	}
	.markdown :global(ol) {
		list-style: decimal;
	}
	.markdown :global(li + li) {
		margin-block-start: 0.5em;
	}
	.markdown :global(li > p) {
		margin-block: 0.5em;
	}
	.markdown :global(li > ul),
	.markdown :global(li > ol) {
		margin: 0.25em 0;
	}
	.markdown :global(li::marker) {
		color: var(--color-neutral-500);
	}

	.markdown :global(code) {
		background: var(--color-neutral-100);
		border: 1px solid var(--color-neutral-200);
		border-radius: var(--radius-sm);
		color: var(--color-neutral-700);
		font-family:
			ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas,
			'Liberation Mono', monospace;
		font-size: 0.875em;
		padding: 0.1em 0.35em;
	}
	.markdown :global(pre) {
		background: var(--color-neutral-100);
		border: 1px solid var(--color-neutral-200);
		border-radius: var(--radius-md);
		color: var(--color-neutral-700);
		font-size: 0.875em;
		line-height: 1.625;
		margin: 0.75em 0;
		overflow-x: auto;
		padding: 0.75rem;
	}
	.markdown :global(pre code) {
		background: none;
		border: 0;
		font-size: inherit;
		padding: 0;
	}

	.markdown :global(blockquote) {
		border-inline-start: 2px solid var(--color-neutral-300);
		color: var(--color-neutral-600);
		margin: 0.75em 0;
		padding-inline-start: 0.875em;
	}

	.markdown :global(a) {
		text-decoration: underline;
		text-underline-offset: 0.15em;
		text-decoration-color: color-mix(in srgb, currentColor 50%, transparent);
	}
	.markdown :global(a:hover) {
		text-decoration-color: currentColor;
	}

	.markdown :global([data-answer-citation]) {
		color: var(--color-blue-800);
		font-size: 0.75em;
		font-weight: 600;
		white-space: nowrap;
	}

	.markdown :global(hr) {
		border: 0;
		border-block-start: 1px solid var(--color-neutral-200);
		margin: 1.25em 0;
	}

	.markdown :global(.table-scroll) {
		margin-block: 1em;
		overflow-x: auto;
	}
	.markdown :global(table) {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.875em;
		font-variant-numeric: tabular-nums;
		line-height: 1.5;
		overflow-wrap: normal;
	}
	.markdown :global(th),
	.markdown :global(td) {
		border-bottom: 1px solid var(--color-neutral-200);
		padding: 0.5rem;
		vertical-align: top;
	}
	.markdown :global(th) {
		background: var(--color-neutral-100);
		font-weight: 600;
	}
	.markdown :global(th:not([align])) {
		text-align: start;
	}
</style>
