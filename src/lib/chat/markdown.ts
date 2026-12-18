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
		markdown.use({
			extensions: [
				{
					name: 'insightCitation',
					level: 'inline',
					start(src) {
						const start = src.indexOf('[[insight-citation:');
						return start === -1 ? undefined : start;
					},
					tokenizer(src) {
						const marker = /^\[\[insight-citation:(\d+)\]\]/.exec(src);
						if (marker && citations[Number(marker[1])]) {
							return {
								type: 'insightCitation',
								raw: marker[0],
								index: Number(marker[1]),
							};
						}
					},
					renderer(token) {
						const entry = citations[token.index];
						const href = escapeHtml(citationHref(entry.citation, entry.ranges));
						const source = escapeHtml(entry.citation.document_name);
						const label = entry.verified ? '' : ' (Unverified)';
						const status = entry.verified ? 'verified' : 'unverified';
						return `<a data-answer-citation="${status}" href="${href}" title="${source}">“${escapeHtml(entry.quote)}”${label}</a>`;
					},
				},
			],
		});
	}
	return markdown.parse(content, { async: false });
}
