<script lang="ts">
	import { getDocumentFigure } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import type {
		DocumentExtraction,
		SourceRange,
	} from '#lib/types/documents.js';
	import { renderCanonicalMarkdown } from './canonical-markdown.js';

	interface Props {
		collectionId: string;
		extraction: DocumentExtraction;
		ranges?: SourceRange[];
		figure?: number;
		/** Scope landing and lazy figures to an independent reader viewport. */
		scrollContainer?: HTMLElement;
		onFigureError?: (message: string) => void;
	}

	let {
		collectionId,
		extraction,
		ranges = [],
		figure,
		scrollContainer,
		onFigureError,
	}: Props = $props();
	let article: HTMLElement;
	const html = $derived(
		renderCanonicalMarkdown(extraction.markdown, extraction.figures, ranges),
	);

	$effect(() => {
		const viewport = scrollContainer;
		if (!viewport || (!html && figure === undefined)) return;
		// A rendered highlight takes priority over a block marking hidden syntax.
		const target = ranges.length
			? (article.querySelector('[data-first-citation]') ??
				article.querySelector('[data-citation-block]'))
			: figure !== undefined
				? article.querySelector(`img[data-figure="${figure}"]`)
				: null;
		if (!target) {
			if (figure !== undefined)
				onFigureError?.(
					`Failed to show figure ${figure + 1}: no renderable image at that occurrence.`,
				);
			return;
		}
		if (figure !== undefined) target.setAttribute('data-selected-figure', '');
		return landInPreview(viewport, target);
	});

	function landInPreview(viewport: HTMLElement, target: Element) {
		const offset = () =>
			target.getBoundingClientRect().top -
			viewport.getBoundingClientRect().top -
			viewport.clientTop;
		// Put the beginning of a long quote or tall figure within view, rather
		// than trying to center a target that may be taller than the pane.
		viewport.scrollTop += offset() - viewport.clientHeight / 3;
		const landedAt = offset();
		let expectedScrollTop = viewport.scrollTop;
		let tracking = true;

		const resize = new ResizeObserver(() => {
			if (!tracking || hasScrolled()) return;
			// Lazy images may gain an intrinsic size before their load event;
			// keep the target where it actually landed (including at the edges).
			viewport.scrollTop += offset() - landedAt;
			expectedScrollTop = viewport.scrollTop;
		});
		resize.observe(article);

		function hasScrolled() {
			if (viewport.scrollTop === expectedScrollTop) return false;
			stop();
			return true;
		}

		function stop() {
			tracking = false;
			resize.disconnect();
			viewport.removeEventListener('scroll', hasScrolled);
			viewport.removeEventListener('wheel', stop);
			viewport.removeEventListener('touchmove', stop);
		}

		// A plain scroll event also covers scrollbar drags and keyboard
		// scrolling without mistaking this reader's own writes for user input.
		viewport.addEventListener('scroll', hasScrolled, { passive: true });
		viewport.addEventListener('wheel', stop, { passive: true });
		viewport.addEventListener('touchmove', stop, { passive: true });
		return () => {
			stop();
			target.removeAttribute('data-selected-figure');
		};
	}

	$effect(() => {
		const { document_id, revision, figures } = extraction;
		const collection = collectionId;
		const root = scrollContainer;
		const selected = figure;
		const report = onFigureError;
		if (!html || figures.length === 0) return;
		const node = article;
		const images = node.querySelectorAll<HTMLImageElement>('img[data-figure]');
		if (images.length === 0) return;
		const mime = new Map(
			figures.map((figure) => [figure.occurrence, figure.mime]),
		);
		// eslint-disable-next-line svelte/prefer-svelte-reactivity -- scoped to this effect; the DOM gets the resolved URLs
		const pending = new Map<number, Promise<string | null>>();
		const urls: string[] = [];
		let active = true;

		async function load(occurrence: number) {
			try {
				const bytes = await getDocumentFigure(
					collection,
					document_id,
					revision,
					occurrence,
				);
				if (!active) return null;
				const url = URL.createObjectURL(
					new Blob([bytes], { type: mime.get(occurrence) }),
				);
				urls.push(url);
				return url;
			} catch (error) {
				if (active && occurrence === selected)
					report?.(
						`Failed to load figure ${occurrence + 1}: ${describeError(error)}`,
					);
				return null;
			}
		}

		const observer = new IntersectionObserver(
			(entries) => {
				if (!active) return;
				for (const entry of entries) {
					if (!entry.isIntersecting) continue;
					const image = entry.target as HTMLImageElement;
					const occurrence = Number(image.dataset.figure);
					observer.unobserve(image);
					let source = pending.get(occurrence);
					if (!source) {
						source = load(occurrence);
						pending.set(occurrence, source);
					}
					void source.then((url) => {
						if (!active) return;
						if (url) image.src = url;
						else image.alt += ' (Figure unavailable)';
					});
				}
			},
			{ root, rootMargin: '200px' },
		);
		function onImageError(event: Event) {
			const image = event.target as HTMLImageElement;
			const occurrence = Number(image.dataset.figure);
			if (occurrence === selected)
				report?.(`Failed to display figure ${occurrence + 1}.`);
		}
		for (const image of images) observer.observe(image);
		if (report && selected !== undefined)
			node.addEventListener('error', onImageError, true);
		return () => {
			active = false;
			observer.disconnect();
			node.removeEventListener('error', onImageError, true);
			for (const url of urls) URL.revokeObjectURL(url);
		};
	});
</script>

<article
	aria-label="Document extraction"
	class="reader-markdown text-neutral-800"
	bind:this={article}
>
	<!-- The isolated renderer escapes user data and never emits a source URL for images. -->
	<!-- eslint-disable-next-line svelte/no-at-html-tags -->
	{@html html}
</article>

<style>
	.reader-markdown {
		overflow-wrap: anywhere;
	}
	.reader-markdown :global(p),
	.reader-markdown :global(ul),
	.reader-markdown :global(ol),
	.reader-markdown :global(pre),
	.reader-markdown :global(blockquote),
	.reader-markdown :global(table) {
		margin-block: 0.75em;
	}
	.reader-markdown :global(h1),
	.reader-markdown :global(h2),
	.reader-markdown :global(h3),
	.reader-markdown :global(h4),
	.reader-markdown :global(h5),
	.reader-markdown :global(h6) {
		font-weight: 600;
		line-height: 1.3;
		margin-block: 1.25em 0.5em;
	}
	.reader-markdown :global(h1) {
		font-size: 1.5em;
	}
	.reader-markdown :global(h2) {
		font-size: 1.25em;
	}
	.reader-markdown :global(ul) {
		list-style: disc;
	}
	.reader-markdown :global(ol) {
		list-style: decimal;
	}
	.reader-markdown :global(ul),
	.reader-markdown :global(ol) {
		padding-inline-start: 1.5em;
	}
	.reader-markdown :global(blockquote) {
		border-inline-start: 2px solid var(--color-neutral-300);
		padding-inline-start: 0.875em;
	}
	.reader-markdown :global(code),
	.reader-markdown :global(pre) {
		background: var(--color-neutral-100);
		border-radius: var(--radius-sm);
		font-size: 0.875em;
	}
	.reader-markdown :global(pre) {
		overflow-x: auto;
		padding: 0.75em;
	}
	.reader-markdown :global(pre code) {
		font-size: inherit;
	}
	.reader-markdown :global(a) {
		text-decoration: underline;
	}
	.reader-markdown :global(table) {
		border-collapse: collapse;
		width: 100%;
	}
	.reader-markdown :global(td),
	.reader-markdown :global(th) {
		border: 1px solid var(--color-neutral-300);
		padding: 0.25em 0.5em;
	}
	.reader-markdown :global(img) {
		max-width: 100%;
		border-radius: var(--radius-md);
	}
	.reader-markdown :global(mark) {
		background: var(--color-yellow-200);
		color: var(--color-neutral-900);
	}
	.reader-markdown :global(mark img),
	.reader-markdown :global(img[data-selected-figure]) {
		outline: 2px solid var(--color-yellow-500);
	}
</style>
