import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@testing-library/svelte';
import EvidenceReferences from './EvidenceReferences.svelte';
import type { Citation, PassageRef } from '#lib/types/chat.js';

function citation(fields: Partial<Citation> = {}): Citation {
	return {
		collection_id: 'col1',
		document_id: 'doc-1',
		document_name: 'report.pdf',
		revision: 'rev-1',
		start_byte: 100,
		end_byte: 120,
		...fields,
	};
}

function reference(
	citationFields: Partial<Citation> = {},
	quote?: string,
): PassageRef {
	return {
		citation: citation(citationFields),
		segments: quote === undefined ? [] : [{ text: quote, highlight: true }],
	};
}

function hrefOf(link: HTMLElement): URL {
	return new URL(link.getAttribute('href')!, 'http://localhost');
}

afterEach(cleanup);

describe('EvidenceReferences', () => {
	it('links each stored reference to its revision-bound byte range', () => {
		render(EvidenceReferences, {
			props: {
				evidence: [
					reference(
						{
							document_id: 'doc-1',
							revision: 'rev-a',
							start_byte: 12,
							end_byte: 34,
						},
						'first quoted passage',
					),
					reference(
						{
							document_id: 'doc-2',
							revision: 'rev-b',
							start_byte: 90,
							end_byte: 91,
						},
						'second quoted passage',
					),
				],
			},
		});

		const links = screen.getAllByRole('link');
		expect(links).toHaveLength(2);

		const [first, second] = links.map(hrefOf);
		expect(first.pathname).toBe('/collections/col1/research');
		expect(first.searchParams.get('source')).toBe('doc-1');
		expect(first.searchParams.get('rev')).toBe('rev-a');
		expect(first.searchParams.get('start')).toBe('12');
		expect(first.searchParams.get('end')).toBe('34');
		expect(second.pathname).toBe('/collections/col1/research');
		expect(second.searchParams.get('source')).toBe('doc-2');
		expect(second.searchParams.get('rev')).toBe('rev-b');
		expect(second.searchParams.get('start')).toBe('90');
		expect(second.searchParams.get('end')).toBe('91');

		expect(links[0]).not.toHaveTextContent('report.pdf');
		expect(links[0]).toHaveTextContent('first quoted passage');
		expect(links[1]).toHaveTextContent('second quoted passage');
	});

	it('shows a Unicode match without repeating the filename', () => {
		const quote = 'na\u00efve caf\u00e9 \u2014 \u6771\u4eac\u306e\u6c17\u5019';
		render(EvidenceReferences, {
			props: { evidence: [reference({ document_name: 'rapport.pdf' }, quote)] },
		});

		const link = screen.getByRole('link');
		expect(link).toHaveAccessibleName(quote);
		expect(screen.getByText(quote)).toBeInTheDocument();
		expect(link).not.toHaveTextContent(/page/i);
	});

	it('keeps an empty text read accessible in a group', () => {
		render(EvidenceReferences, {
			props: {
				evidence: [
					{
						citation: citation({ start_byte: 0, end_byte: 0 }),
						segments: [{ text: '', highlight: false }],
					},
				],
			},
		});
		expect(screen.getByRole('link', { name: 'Empty passage' })).toHaveAttribute(
			'href',
			'/collections/col1/research?source=doc-1&rev=rev-1',
		);
	});

	it('encodes the collection path and document query', () => {
		render(EvidenceReferences, {
			props: {
				evidence: [
					reference(
						{
							collection_id: 'col one',
							document_id: 'doc/one',
						},
						'quote',
					),
				],
			},
		});

		const href = screen.getByRole('link').getAttribute('href')!;
		expect(href).toContain('/collections/col%20one/research?source=doc%2Fone&');
		expect(href).toContain('start=100');
		expect(href).toContain('end=120');
	});

	it('renders nothing when the tool cited no passage', () => {
		render(EvidenceReferences, { props: { evidence: [] } });

		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(screen.queryByRole('list')).not.toBeInTheDocument();
	});
});
