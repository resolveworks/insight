import { resolve } from '$app/paths';
import { Marked, Renderer } from 'marked';
import type { AnswerCitation } from '#lib/types/chat.js';
import { citationHref } from './citation-link.js';

function escapeHtml(text: string): string {
	return text
		.replaceAll('&', '&amp;')
		.replaceAll('<', '&lt;')
		.replaceAll('>', '&gt;')
		.replaceAll('"', '&quot;')
		.replaceAll("'", '&#39;');
}

/** Neither model nor user Markdown can introduce HTML, local URLs or remote images. */
export function renderChatMarkdown(
	content: string,
	citations: AnswerCitation[],
	citationOffset: number,
): string {
	const markdown = new Marked({ gfm: true, breaks: true, async: false });
	markdown.use({
		renderer: {
			html({ text }) {
				return escapeHtml(text);
			},
			link({ href, tokens }) {
				const label = this.parser.parseInline(tokens);
				return /^(?:https?:\/\/|mailto:)/i.test(href)
					? `<a href="${escapeHtml(href)}" target="_blank" rel="noopener noreferrer">${label}</a>`
					: label;
			},
			table(token) {
				// Keep wide tables scrollable independently of the conversation.
				return `<div class="table-scroll">${Renderer.prototype.table.call(this, token)}</div>`;
			},
			image({ text }) {
				return escapeHtml(text);
			},
		},
	});
	if (citations.length) {
		const targets = new Map(citations);
		let number = citationOffset;
		markdown.use({
			extensions: [
				{
					name: 'insightCitation',
					level: 'inline',
					tokenizer(src) {
						if (this.lexer.state.inLink) return;
						// Models sometimes wrap just the citation in Markdown backticks.
						const match = /^(`*)(\[\d+(?:#\d+)?\])\1(?!\()/.exec(src);
						if (!match) return;
						const reference = targets.get(match[2]);
						if (reference)
							return { type: 'insightCitation', raw: match[0], reference };
					},
					renderer({ reference }) {
						const [href, evidence] =
							'document' in reference
								? [
										resolve(
											`collections/${reference.document.collection_id}/files/${reference.document.file_id}`,
										),
										reference.document.file_name,
									]
								: [
										citationHref(reference.citation),
										`${reference.citation.file_name}\n${reference.text}`,
									];
						number++;
						return `<a data-answer-citation href="${escapeHtml(href)}" title="${escapeHtml(evidence)}">[${number}]</a>`;
					},
				},
			],
		});
	}
	return markdown.parse(content, { async: false });
}
