import { describe, it, expect, afterEach } from 'vitest';
import { render, cleanup, screen } from '@testing-library/svelte';
import DocumentUnits from './DocumentUnits.svelte';
import type { DocumentOutline, UnitSet } from '#lib/types/documents.js';

type Location = DocumentOutline['locations'][number];

function location(number: number, sheet: string | null = null): Location {
	return { number, start: number * 100, end: number * 100 + 90, sheet };
}

function units(kind: UnitSet['kind'], total: number): UnitSet {
	return { kind, total };
}

afterEach(() => {
	cleanup();
});

describe('DocumentUnits', () => {
	it('counts the units the extractor reported', () => {
		render(DocumentUnits, {
			props: { units: units('page', 1), locations: [location(1)] },
		});

		expect(screen.getByText('1 page', { exact: false })).toBeVisible();
	});

	it('says how many units kept text when the extractor reported an empty unit', () => {
		render(DocumentUnits, {
			props: {
				units: units('page', 4),
				locations: [location(1), location(2), location(4)],
			},
		});

		expect(
			screen.getByText('4 pages · 3 with extracted text', { exact: false }),
		).toBeVisible();
		expect(screen.getByText('Page 1')).toBeVisible();
		expect(screen.getByText('Page 2')).toBeVisible();
		expect(screen.getByText('Page 4')).toBeVisible();
		expect(screen.queryByText('Page 3')).not.toBeInTheDocument();
	});

	it('names sheets by the name the extractor supplied', () => {
		render(DocumentUnits, {
			props: {
				units: units('sheet', 2),
				locations: [location(1, 'Q1'), location(2)],
			},
		});

		expect(screen.getByText('Sheet Q1')).toBeVisible();
		expect(screen.getByText('Sheet 2')).toBeVisible();
		expect(screen.getByText('2 sheets', { exact: false })).toBeVisible();
	});

	it('summarises the labels it does not list one by one', () => {
		const many = Array.from({ length: 30 }, (_, index) => location(index + 1));
		render(DocumentUnits, {
			props: { units: units('slide', 30), locations: many },
		});

		expect(screen.getByText('Slide 1')).toBeVisible();
		expect(screen.getByText('Slide 24')).toBeVisible();
		expect(screen.queryByText('Slide 25')).not.toBeInTheDocument();
		expect(screen.getByText('and 6 more')).toBeVisible();
	});

	it('shows only the total when no unit kept a text range', () => {
		const { container } = render(DocumentUnits, {
			props: { units: units('page', 3), locations: [] },
		});

		expect(screen.getByText('3 pages')).toBeVisible();
		expect(container.querySelectorAll('li')).toHaveLength(0);
	});
});
