import type { Token, Tokens, MarkedToken } from 'marked';
import type { SourceRange } from '#lib/types/documents.js';

/** A lexer input slice, with positions in the normalized canonical source. */
export class Source {
	constructor(
		readonly text: string,
		private readonly offsets: number | readonly number[] = 0,
	) {}

	at(index: number): number {
		return typeof this.offsets === 'number'
			? this.offsets + index
			: this.offsets[index];
	}

	/** The source extent, excluding synthetic indentation and trailing newlines. */
	extent() {
		let lo = 0;
		let hi = this.text.length - 1;
		while (lo <= hi && this.at(lo) < 0) lo++;
		while (lo <= hi && this.at(hi) < 0) hi--;
		return lo <= hi ? { start: this.at(lo), end: this.at(hi) + 1 } : null;
	}

	slice(start: number, end = this.text.length): Source {
		return new Source(
			this.text.slice(start, end),
			typeof this.offsets === 'number'
				? this.offsets + start
				: this.offsets.slice(start, end),
		);
	}
}

/** Convert stored bytes once, allowing for Marked's CRLF and CR normalization. */
export function sourceRanges(markdown: string, ranges: SourceRange[]) {
	const stops = [
		...new Set(
			ranges.flatMap(({ start_byte, end_byte }) => [start_byte, end_byte]),
		),
	].sort((a, b) => a - b);
	const offsets = new Map<number, { start: number; end: number }>();
	let byte = 0;
	let index = 0;
	let stop = 0;
	for (let i = 0; stop < stops.length && i <= markdown.length;) {
		const code = markdown.codePointAt(i);
		const crlf = code === 13 && markdown[i + 1] === '\n';
		const bytes =
			code === undefined
				? 0
				: crlf
					? 2
					: code < 0x80
						? 1
						: code < 0x800
							? 2
							: code < 0x10000
								? 3
								: 4;
		const width = bytes === 4 ? 2 : 1;
		if (stops[stop] < byte)
			throw new Error('The extraction returned a range inside a UTF-8 scalar');
		if (stops[stop] === byte) {
			offsets.set(stops[stop++], { start: index, end: index });
		}
		if (crlf && stops[stop] === byte + 1) {
			offsets.set(stops[stop++], { start: index, end: index + 1 });
		}
		byte += bytes;
		index += width;
		i += crlf ? 2 : width;
	}
	return ranges.map(({ start_byte, end_byte }) => {
		const start = offsets.get(start_byte);
		const end = offsets.get(end_byte);
		if (!start || !end)
			throw new Error('The extraction returned an invalid source range');
		return { start: start.start, end: end.end };
	});
}

/** Split while retaining the position of each line or unescaped table cell. */
function split(
	source: Source,
	separator: RegExp,
	separatorWidth?: number,
): Source[] {
	const parts: Source[] = [];
	let start = 0;
	for (const match of source.text.matchAll(separator)) {
		parts.push(
			source.slice(
				start,
				match.index + match[0].length - (separatorWidth ?? match[0].length),
			),
		);
		start = match.index + match[0].length;
	}
	parts.push(source.slice(start));
	return parts;
}

/** Remove structural syntax while carrying through the offsets of the rest. */
function omit(source: Source, pattern: RegExp, tail = 0): Source {
	const parts: string[] = [];
	const offsets: number[] = [];
	let cursor = 0;
	function take(end: number) {
		parts.push(source.text.slice(cursor, end));
		for (; cursor < end; cursor++) offsets.push(source.at(cursor));
	}
	for (const match of source.text.matchAll(pattern)) {
		take(match.index);
		cursor = match.index + match[0].length - tail;
	}
	if (parts.length === 0) return source;
	take(source.text.length);
	return new Source(parts.join(''), offsets);
}

/** Marked dedents each container line, occasionally expanding a leading tab. */
function alignLines(source: Source, text: string): Source {
	if (source.text.startsWith(text)) return source.slice(0, text.length);
	const lines = split(source, /\n/g);
	const offsets: number[] = [];
	const target = text.split('\n');
	let cursor = 0;
	for (const [i, line] of target.entries()) {
		const original = lines[i];
		const indent = /^[ \t]*/.exec(line)![0].length;
		const from = original ? /^[ \t]*/.exec(original.text)![0].length : 0;
		// Align only text with the same spelling on this source line. A detached
		// synthetic character must never point to a different occurrence.
		const same = original?.text.slice(from).startsWith(line.slice(indent));
		for (let j = 0; j < line.length; j++) {
			const k = from + j - indent;
			offsets.push(
				same && (k >= 0 || from > 0) ? original.at(Math.max(0, k)) : -1,
			);
		}
		cursor += original?.text.length ?? 0;
		if (i + 1 < target.length)
			offsets.push(cursor < source.text.length ? source.at(cursor) : -1);
		cursor++;
	}
	return new Source(text, offsets);
}

/** Locate lexer tokens in source order, not by searching for their display text. */
function* spans(tokens: Token[], source: Source) {
	let cursor = 0;
	for (const token of tokens) {
		const end = cursor + token.raw.length;
		if (source.text.startsWith(token.raw, cursor)) {
			yield [token as MarkedToken, source.slice(cursor, end)] as const;
		}
		cursor = end;
	}
}

/** Associate renderable lexer leaves with their canonical source, through Markdown structure. */
export function locateTokens(tokens: Token[], markdown: string, first: number) {
	const locations = new WeakMap<Token, Source>();
	let anchor: Token | undefined;
	const root = new Source(markdown);
	for (const [token, source] of spans(tokens, root)) {
		if (source.at(0) <= first) anchor = token;
		visit(token, source);
	}
	return { locations, anchor };

	function visitChildren(tokens: Token[], source: Source) {
		for (const [token, child] of spans(tokens, source)) visit(token, child);
	}

	function visit(token: MarkedToken, source: Source) {
		switch (token.type) {
			case 'list':
				for (const [item, raw] of spans(token.items, source)) visit(item, raw);
				break;
			case 'list_item': {
				const body = source.slice(
					/^ {0,3}(?:[*+-]|\d{1,9}[.)])/.exec(source.text)![0].length,
				);
				// For loose lists Marked puts a normalized checkbox back in the first paragraph.
				const firstToken = token.tokens[0];
				const checkbox =
					firstToken?.type === 'paragraph' ? firstToken.tokens?.[0] : null;
				const check = token.task
					? /^[ \t]*\[[ xX]\][ \t]+/.exec(body.text)
					: null;
				const text = alignLines(body.slice(check?.[0].length ?? 0), token.text);
				if (check && checkbox?.type === 'checkbox') {
					const prefix = checkbox.raw;
					const positions = Array.from({ length: prefix.length }, (_, i) =>
						body.at(check[0].length - prefix.length + i),
					);
					for (let i = 0; i < text.text.length; i++) positions.push(text.at(i));
					visitChildren(
						token.tokens,
						new Source(prefix + text.text, positions),
					);
				} else {
					// A tight task's checkbox is a synthetic block before the item text.
					visitChildren(
						firstToken?.type === 'checkbox'
							? token.tokens.slice(1)
							: token.tokens,
						text,
					);
				}
				break;
			}
			case 'blockquote': {
				// Children are lexed line by line, and may themselves be quotes
				// with lazy continuation lines. Strip only this frame's marker.
				const body = omit(source, /^ {0,3}>[ \t]?/gm);
				let cursor = 0;
				for (const child of token.tokens) {
					if (body.text[cursor] === '\n' && !child.raw.startsWith('\n'))
						cursor++;
					let end = cursor + child.raw.length;
					if (!body.text.startsWith(child.raw, cursor)) {
						// Each raw child's indentation can differ after expansion
						// of tabs. Consume its source lines rather than those spaces.
						end = cursor;
						for (
							let line = child.raw.indexOf('\n');
							line >= 0;
							line = child.raw.indexOf('\n', line + 1)
						) {
							const newline = body.text.indexOf('\n', end);
							end = newline < 0 ? body.text.length : newline + 1;
						}
						if (!child.raw.endsWith('\n')) {
							const newline = body.text.indexOf('\n', end);
							end = newline < 0 ? body.text.length : newline;
						}
					}
					visit(
						child as MarkedToken,
						alignLines(body.slice(cursor, end), child.raw),
					);
					cursor = end;
				}
				break;
			}
			case 'table': {
				const lines = split(source, /\n/g);
				visitRow(token.header, lines[0]);
				for (const [i, cells] of token.rows.entries())
					visitRow(cells, lines[i + 2]);
				break;
			}
			case 'heading': {
				const marker = /^ {0,3}#{1,6}(?:[ \t]+|$)/.exec(source.text);
				const body = source.slice(marker?.[0].length ?? 0);
				const start = body.text.length - body.text.trimStart().length;
				visitChildren(
					token.tokens,
					body.slice(start, start + token.text.length),
				);
				break;
			}
			case 'em':
			case 'strong':
			case 'del': {
				const delimiter = (token.raw.length - token.text.length) / 2;
				visitChildren(
					token.tokens,
					source.slice(delimiter, delimiter + token.text.length),
				);
				break;
			}
			case 'link': {
				if (token.autolink) {
					const start = source.text.startsWith('<') ? 1 : 0;
					locations.set(token, source.slice(start, start + token.text.length));
				} else {
					// Bracket escapes in a label are consumed by the link tokenizer,
					// except inside literal code spans. Anchor to the label start.
					let length = 0;
					const label = source.slice(1);
					const offsets: number[] = [];
					for (let i = 0; i < token.text.length; i++, length++) {
						if (
							label.text[length] === '\\' &&
							label.text[length + 1] === token.text[i] &&
							'[]'.includes(token.text[i])
						)
							length++;
						offsets.push(
							label.text[length] === token.text[i] ? label.at(length) : -1,
						);
					}
					visitChildren(token.tokens, new Source(token.text, offsets));
				}
				break;
			}
			case 'code': {
				const start =
					token.codeBlockStyle === 'indented'
						? 0
						: source.text.indexOf('\n') + 1;
				locations.set(token, alignLines(source.slice(start), token.text));
				break;
			}
			case 'codespan': {
				const fence = /^`+/.exec(source.text)![0].length;
				const start =
					fence + (source.text.length - 2 * fence > token.text.length ? 1 : 0);
				locations.set(token, source.slice(start, start + token.text.length));
				break;
			}
			case 'paragraph':
			case 'text':
				if (token.tokens)
					visitChildren(token.tokens, alignLines(source, token.text));
				else locations.set(token, source);
				break;
			default:
				locations.set(token, source);
		}
	}

	function visitRow(cells: Tokens.TableCell[], line: Source) {
		// An even number of preceding backslashes does not escape a pipe.
		const parts = split(line, /(?<!\\)(?:\\\\)*\|/g, 1);
		if (!parts[0]?.text.trim()) parts.shift();
		for (const [i, cell] of cells.entries()) {
			if (!cell.text || !parts[i]) continue;
			const part = parts[i];
			const body = part.slice(
				part.text.length - part.text.trimStart().length,
				part.text.trimEnd().length,
			);
			visitChildren(cell.tokens, omit(body, /\\\|/g, 1));
		}
	}
}
