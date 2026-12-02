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
