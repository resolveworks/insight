import { Lexer, Parser, Renderer, type Tokens } from 'marked';
import type { FigureHandle, SourceRange } from '#lib/types/documents.js';
import { locateTokens, sourceRanges, type Source } from './markdown-source.js';

// Xberg emits image_{index}.{format}. An href is never used as a URL; it
// must name a retained occurrence with a matching, renderable raster MIME.
const figureName = /^image_(0|[1-9][0-9]*)\.([a-z0-9]+)$/i;
const rasterMime = new Map([
	['jpeg', 'image/jpeg'],
	['jpg', 'image/jpeg'],
	['png', 'image/png'],
	['gif', 'image/gif'],
	['webp', 'image/webp'],
	['bmp', 'image/bmp'],
	['tif', 'image/tiff'],
	['tiff', 'image/tiff'],
	['jp2', 'image/jp2'],
	['jpeg2000', 'image/jp2'],
]);

const numericEntity = /&#(?:(\d{1,7})|[Xx]([\da-fA-F]{1,6}));/g;
const entities = /&(?:#\d{1,7}|#[Xx][\da-fA-F]{1,6}|\w+);/y;

function escape(text: string, literal = true): string {
	const escaped = text.replace(
		literal
			? /[&<>"']/g
			: /[<>"']|&(?!(?:#\d{1,7}|#[Xx][\da-fA-F]{1,6}|\w+);)/g,
		(char) => {
			switch (char) {
				case '&':
					return '&amp;';
				case '<':
					return '&lt;';
				case '>':
					return '&gt;';
				case '"':
					return '&quot;';
				default:
					return '&#39;';
			}
		},
	);
	// Use CommonMark's scalar value rather than the HTML parser's C1 remapping.
	return literal
		? escaped
		: escaped.replace(
				numericEntity,
				(_, dec: string | undefined, hex: string) => {
					const code =
						dec === undefined ? Number.parseInt(hex, 16) : Number(dec);
					return code === 0 ||
						code > 0x10ffff ||
						(code >= 0xd800 && code <= 0xdfff)
						? '\ufffd'
						: escape(String.fromCodePoint(code));
				},
			);
}

type Span = { start: number; end: number };

/** Render the union of visible source ranges, with a separate target for pair one. */
function highlighter(spans: Span[]) {
	const first = spans[0];
	const union: Span[] = [];
	for (const span of [...spans].sort((a, b) => a.start - b.start)) {
		if (span.start === span.end) continue;
		const last = union.at(-1);
		if (last && last.end >= span.start) last.end = Math.max(last.end, span.end);
		else union.push({ ...span });
	}

	function markAt(start: number, end: number) {
		if (start < 0 || end <= start) return 0;
		if (
			first &&
			first.start < first.end &&
			first.start < end &&
			start < first.end
		)
			return 2;
		let lo = 0;
		let hi = union.length;
		while (lo < hi) {
			const mid = (lo + hi) >>> 1;
			if (union[mid].end <= start) lo = mid + 1;
			else hi = mid;
		}
		return +(lo < union.length && union[lo].start < end);
	}

	function mark(html: string, kind: number): string {
		return kind
			? `<mark${kind === 2 ? ' data-first-citation' : ''}>${html}</mark>`
			: html;
	}

	function markSource(source: Source) {
		const extent = source.extent();
		return extent ? markAt(extent.start, extent.end) : 0;
	}

	return {
		text(text: string, source: Source | undefined, literal = true) {
			if (!source || !markSource(source)) {
				return escape(text, literal);
			}
			let out = '';
			let cursor = 0;
			let last = 0;
			for (let i = 0; i < text.length;) {
				// An entity renders atomically. Never introduce a tag mid-entity
				// (or between the two UTF-16 halves of one scalar).
				entities.lastIndex = i;
				const entity = !literal && text[i] === '&' ? entities.exec(text) : null;
				const end =
					i + (entity?.[0].length ?? (text.codePointAt(i)! > 0xffff ? 2 : 1));
				const kind = markAt(source.at(i), source.at(end - 1) + 1);
				if (kind !== last) {
					out += mark(escape(text.slice(cursor, i), literal), last);
					cursor = i;
					last = kind;
				}
				i = end;
			}
			return out + mark(escape(text.slice(cursor), literal), last);
		},
		atom(html: string, source: Source | undefined) {
			return source ? mark(html, markSource(source)) : html;
		},
	};
}

/** Parse the complete canonical Markdown using an isolated, safe Marked renderer. */
export function renderCanonicalMarkdown(
	markdown: string,
	figures: FigureHandle[],
	ranges: SourceRange[],
) {
	const normalized = markdown.replace(/\r\n?/g, '\n');
	const tokens = Lexer.lex(normalized, { gfm: true });
	const spans = sourceRanges(markdown, ranges);
	const { locations, anchor } =
		spans.length > 0
			? locateTokens(tokens, normalized, spans[0].start)
			: { locations: null, anchor: undefined };
	const highlight = highlighter(spans);
	const retained = new Map(
		figures.map((figure) => [figure.occurrence, figure.mime]),
	);

	const anchored = new Set<number>();
	class SafeRenderer extends Renderer {
		override html(token: Tokens.HTML | Tokens.Tag) {
			const text = highlight.text(token.text, locations?.get(token));
			return token.block ? `<pre>${text}</pre>\n` : text;
		}

		override text(token: Tokens.Text | Tokens.Escape) {
			if ('tokens' in token && token.tokens)
				return this.parser.parseInline(token.tokens);
			const source = locations?.get(token);
			if (token.type === 'escape')
				return highlight.atom(escape(token.text), source);
			// Marked may decode numeric entities into token.text, or flag it as
			// already escaped within HTML. Use raw so source indices still apply.
			return highlight.text(token.raw, source, token.escaped === true);
		}

		override codespan(token: Tokens.Codespan) {
			return `<code>${highlight.text(token.text, locations?.get(token))}</code>`;
		}

		override code(token: Tokens.Code) {
			const text = highlight.text(token.text, locations?.get(token));
			return `<pre><code>${text}${token.text && !token.text.endsWith('\n') ? '\n' : ''}</code></pre>\n`;
		}

		override link(token: Tokens.Link) {
			const text = token.autolink
				? highlight.text(token.text, locations?.get(token))
				: this.parser.parseInline(token.tokens);
			if (!/^(?:https?:\/\/|mailto:)/i.test(token.href)) return text;
			return `<a href="${escape(token.href, token.autolink === true)}" target="_blank" rel="noopener noreferrer">${text}</a>`;
		}

		override image(token: Tokens.Image) {
			const match = figureName.exec(token.href);
			const occurrence = match ? Number(match[1]) : -1;
			const mime = retained.get(occurrence);
			const number = occurrence + 1;
			const source = locations?.get(token);
			if (!match || !mime || rasterMime.get(match[2].toLowerCase()) !== mime) {
				return highlight.atom(
					escape(token.text || '[Image not available]'),
					source,
				);
			}
			const alt = escape(token.text || `Figure ${number}`);
			const id = anchored.has(occurrence) ? '' : ` id="figure-${occurrence}"`;
			anchored.add(occurrence);
			return highlight.atom(
				`<img${id} data-figure="${occurrence}" alt="${alt}" decoding="async">`,
				source,
			);
		}
	}

	const parser = new Parser({ renderer: new SafeRenderer(), gfm: true });
	if (!anchor) return parser.parse(tokens);
	// If the first range includes only non-rendering Markdown syntax, scroll
	// to its containing block without pretending nearby text was cited.
	return tokens
		.map(
			(token) =>
				(token === anchor ? '<span data-citation-block></span>' : '') +
				parser.parse([token]),
		)
		.join('');
}
