import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup } from '@testing-library/svelte';
import EvidenceReferences from './EvidenceReferences.svelte';
import type { Citation, EvidenceRef } from '#lib/types/chat.js';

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
): EvidenceRef {
	return {
		citation: citation(citationFields),
		...(quote === undefined ? {} : { quote }),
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

		expect(links[0]).toHaveTextContent('report.pdf');
		expect(links[0]).toHaveTextContent('first quoted passage');
		expect(links[1]).toHaveTextContent('second quoted passage');
	});

	it('shows the document name and quote verbatim, never a page label', () => {
		const quote = 'na\u00efve caf\u00e9 \u2014 \u6771\u4eac\u306e\u6c17\u5019';
		render(EvidenceReferences, {
			props: { evidence: [reference({ document_name: 'rapport.pdf' }, quote)] },
		});

		const link = screen.getByRole('link');
		expect(link).toHaveTextContent('rapport.pdf');
		expect(screen.getByText(quote)).toBeInTheDocument();
		expect(link).not.toHaveTextContent(/page/i);
	});

	it('lists a reference without a quote as its document only', () => {
		render(EvidenceReferences, {
			props: {
				evidence: [
					reference({ document_id: 'doc-2', document_name: 'notes.txt' }),
				],
			},
		});

		const link = screen.getByRole('link');
		expect(link.textContent?.trim()).toBe('notes.txt');
		expect(hrefOf(link).pathname).toBe('/collections/col1/research');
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

	it('links a tool figure to its retained revision and occurrence', () => {
		render(EvidenceReferences, {
			props: {
				evidence: [
					{
						figure: {
							collection_id: 'col1',
							document_id: 'doc-1',
							revision: 'retained-root',
							occurrence: 3,
						},
					},
				],
			},
		});
		const href = hrefOf(screen.getByRole('link', { name: 'Figure 4' }));
		expect(href.pathname).toBe('/collections/col1/research');
		expect(href.searchParams.get('source')).toBe('doc-1');
		expect(href.searchParams.get('rev')).toBe('retained-root');
		expect(href.searchParams.get('figure')).toBe('3');
	});

	it('renders nothing when the tool cited no passage', () => {
		render(EvidenceReferences, { props: { evidence: [] } });

		expect(screen.queryByRole('link')).not.toBeInTheDocument();
		expect(screen.queryByRole('list')).not.toBeInTheDocument();
	});
});
