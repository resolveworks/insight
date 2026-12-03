<script lang="ts">
	import { renderChatMarkdown } from '#lib/chat/markdown.js';
	import { followSource } from '#lib/navigation/source-origin.js';
	import type { AnswerCitation } from '#lib/types/chat.js';

	type Props = {
		content: string;
		citations?: AnswerCitation[];
	};

	let { content, citations = [] }: Props = $props();
	const html = $derived(renderChatMarkdown(content, citations));

	function sourceLinks(node: HTMLElement) {
		function click(event: MouseEvent) {
			if (!(event.target instanceof Element)) return;
			const link = event.target.closest<HTMLAnchorElement>(
				'a[data-answer-citation]',
			);
			if (link)
				followSource(
					event,
					link.pathname + link.search,
					'Back to conversation',
				);
		}
		node.addEventListener('click', click);
		return { destroy: () => node.removeEventListener('click', click) };
	}
</script>

<div class="markdown" use:sourceLinks>
	<!-- eslint-disable-next-line svelte/no-at-html-tags -- isolated renderer escapes raw HTML, URLs and quotes -->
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
		margin: 0.75em 0;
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
		margin: 1.25em 0 0.5em;
	}
	.markdown :global(h1),
	.markdown :global(h2),
	.markdown :global(h3) {
		font-size: 1rem;
	}
	.markdown :global(h4),
	.markdown :global(h5),
	.markdown :global(h6) {
		font-size: 0.875rem;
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
	.markdown :global(li) {
		margin: 0.25em 0;
	}
	.markdown :global(li > p) {
		margin: 0;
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
		font-size: 0.75rem;
		padding: 0.1em 0.35em;
	}
	.markdown :global(pre) {
		background: var(--color-neutral-100);
		border: 1px solid var(--color-neutral-200);
		border-radius: var(--radius-md);
		color: var(--color-neutral-700);
		font-size: 0.75rem;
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
		color: var(--color-neutral-500);
		margin: 0.75em 0;
		padding-inline-start: 0.875em;
	}

	.markdown :global(a) {
		text-decoration: underline;
		text-underline-offset: 2px;
	}

	.markdown :global([data-answer-citation]) {
		color: var(--color-blue-800);
		white-space: pre-wrap;
	}
	.markdown :global([data-answer-citation='unverified']) {
		color: var(--color-red-700);
	}

	.markdown :global(hr) {
		border: 0;
		border-block-start: 1px solid var(--color-neutral-200);
		margin: 1.25em 0;
	}

	.markdown :global(table) {
		border-collapse: collapse;
		font-size: 0.875em;
		margin: 0.75em 0;
		width: 100%;
	}
	.markdown :global(th),
	.markdown :global(td) {
		border: 1px solid var(--color-neutral-200);
		padding: 0.375rem 0.5rem;
		text-align: start;
		vertical-align: top;
	}
	.markdown :global(th) {
		background: var(--color-neutral-100);
		font-weight: 600;
	}

	.markdown :global(img) {
		border-radius: var(--radius-md);
		max-width: 100%;
	}
</style>
