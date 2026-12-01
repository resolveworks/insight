import { describe, it, expect, afterEach } from 'vitest';
import { render, cleanup, screen } from '@testing-library/svelte';
import DocumentPassage from './DocumentPassage.svelte';
import type { Passage, TextSegment } from '#lib/types/documents.js';

function passage(overrides: Partial<Passage> = {}): Passage {
	const segments: TextSegment[] = [
		{ text: 'Der Bericht sagt ', highlight: false },
		{ text: '„nein“', highlight: true },
		{ text: ', und das bleibt.', highlight: false },
	];
	return {
		citation: {
			collection_id: 'col1',
			document_id: 'doc1',
			document_name: 'field-notes.pdf',
			revision: 'rev-1',
			start_byte: 100,
			end_byte: 160,
		},
		segments,
		unit_kind: 'page',
		labels: [{ number: 3 }],
		total_bytes: 4096,
		has_more_before: true,
		has_more_after: true,
		figures: [],
		...overrides,
	};
}

afterEach(() => {
	cleanup();
});

describe('DocumentPassage', () => {
	it('names the units the backend mapped the passage to', () => {
		render(DocumentPassage, {
			props: { passage: passage({ labels: [{ number: 3 }, { number: 4 }] }) },
		});

		expect(screen.getByText('Page 3')).toBeVisible();
		expect(screen.getByText('Page 4')).toBeVisible();
	});

	it('names a slide and a sheet by what the extractor reported', () => {
		const { rerender } = render(DocumentPassage, {
			props: {
				passage: passage({ unit_kind: 'slide', labels: [{ number: 12 }] }),
			},
		});
		expect(screen.getByText('Slide 12')).toBeVisible();

		rerender({
			passage: passage({
				unit_kind: 'sheet',
				labels: [{ number: 2, sheet: 'Budget' }, { number: 5 }],
			}),
		});

		expect(screen.getByText('Sheet Budget')).toBeVisible();
		expect(screen.getByText('Sheet 5')).toBeVisible();
	});

	it('shows no unit at all when the extractor mapped none', () => {
		const { container } = render(DocumentPassage, {
			props: { passage: passage({ labels: [], unit_kind: undefined }) },
		});

		expect(container.querySelectorAll('span')).toHaveLength(0);
		expect(container.textContent).not.toMatch(/Page|Slide|Sheet|Unit/);
	});

	it('numbers a unit of an unpaginated document without inventing a page', () => {
		render(DocumentPassage, {
			props: {
				passage: passage({ unit_kind: undefined, labels: [{ number: 7 }] }),
			},
		});

		expect(screen.getByText('Unit 7')).toBeVisible();
		expect(screen.queryByText('Page 7')).not.toBeInTheDocument();
	});

	it('renders the backend segments as the passage text', () => {
		const { container } = render(DocumentPassage, {
			props: { passage: passage() },
		});

		expect(container.querySelector('pre')?.textContent).toBe(
			'Der Bericht sagt „nein“, und das bleibt.',
		);
		expect(container.querySelector('mark')?.textContent).toBe('„nein“');
	});

	it('shows an optional heading above the passage', () => {
		const { container, rerender } = render(DocumentPassage, {
			props: { passage: passage(), title: 'Cited passage' },
		});
		expect(
			screen.getByRole('heading', { level: 2, name: 'Cited passage' }),
		).toBeVisible();

		rerender({ passage: passage(), title: undefined });
		expect(container.querySelector('h2')).toBeNull();
	});
});
