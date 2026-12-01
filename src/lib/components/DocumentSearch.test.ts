import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, cleanup, screen, fireEvent } from '@testing-library/svelte';
import DocumentSearch from './DocumentSearch.svelte';
import { FIND_DEBOUNCE_MS } from './document-reader.js';
import type { Passage } from '#lib/types/documents.js';

function match(startByte: number, quote: string): Passage {
	return {
		citation: {
			collection_id: 'col1',
			document_id: 'doc1',
			document_name: 'field-notes.pdf',
			revision: 'rev-1',
			start_byte: startByte,
			end_byte: startByte + quote.length,
		},
		segments: [
			{ text: '…', highlight: false },
			{ text: quote, highlight: true },
			{ text: '…', highlight: false },
		],
		unit_kind: 'page',
		labels: [],
		total_bytes: 10_000,
		has_more_before: true,
		has_more_after: true,
		figures: [],
	};
}

const matches = [
	match(0, 'needle'),
	match(120, 'needle'),
	match(900, 'needle'),
];

interface SearchOptions {
	query?: string;
	matches?: Passage[];
	activeMatch?: number;
	limit?: number;
	error?: string | null;
	disabled?: boolean;
	onfind?: (query: string) => void;
	onprevious?: () => void;
	onnext?: () => void;
	onclear?: () => void;
}

function renderSearch(options: SearchOptions = {}) {
	const handlers = {
		onfind: vi.fn(),
		onprevious: vi.fn(),
		onnext: vi.fn(),
		onclear: vi.fn(),
	};
	return {
		handlers,
		...render(DocumentSearch, {
			props: {
				query: '',
				matches: [],
				activeMatch: 0,
				limit: 50,
				error: null,
				...handlers,
				...options,
			},
		}),
	};
}

beforeEach(() => {
	vi.useFakeTimers();
});

afterEach(() => {
	cleanup();
	vi.useRealTimers();
	vi.restoreAllMocks();
});

describe('DocumentSearch', () => {
	it('finds a literal phrase once typing settles', async () => {
		const { handlers } = renderSearch();

		await fireEvent.input(
			screen.getByRole('textbox', { name: 'Find in document' }),
			{
				target: { value: 'needle' },
			},
		);

		expect(handlers.onfind).not.toHaveBeenCalled();

		await vi.advanceTimersByTimeAsync(FIND_DEBOUNCE_MS);

		expect(handlers.onfind).toHaveBeenCalledWith('needle');
	});

	it('finds only the text typed last', async () => {
		const { handlers } = renderSearch();
		const input = screen.getByRole('textbox', { name: 'Find in document' });

		await fireEvent.input(input, { target: { value: 'nee' } });
		await vi.advanceTimersByTimeAsync(FIND_DEBOUNCE_MS - 1);
		await fireEvent.input(input, { target: { value: 'needle' } });
		await vi.advanceTimersByTimeAsync(FIND_DEBOUNCE_MS);

		expect(handlers.onfind).toHaveBeenCalledTimes(1);
		expect(handlers.onfind).toHaveBeenCalledWith('needle');
	});

	it('shows which match of how many is on screen', () => {
		renderSearch({ query: 'needle', matches, activeMatch: 1 });

		expect(screen.getByRole('status')).toHaveTextContent('2 of 3');
	});

	it('steps between matches and stops at the ends', async () => {
		const { rerender, handlers } = renderSearch({
			query: 'needle',
			matches,
			activeMatch: 1,
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Next match' }));
		expect(handlers.onnext).toHaveBeenCalled();

		await fireEvent.click(
			screen.getByRole('button', { name: 'Previous match' }),
		);
		expect(handlers.onprevious).toHaveBeenCalled();

		await rerender({
			query: 'needle',
			matches,
			activeMatch: 2,
			limit: 50,
			error: null,
		});
		expect(screen.getByRole('button', { name: 'Next match' })).toBeDisabled();
		expect(
			screen.getByRole('button', { name: 'Previous match' }),
		).toBeEnabled();

		await rerender({
			query: 'needle',
			matches,
			activeMatch: 0,
			limit: 50,
			error: null,
		});
		expect(
			screen.getByRole('button', { name: 'Previous match' }),
		).toBeDisabled();
	});

	it('reports a find that found nothing and disables both steps', () => {
		renderSearch({ query: 'missing', matches: [] });

		expect(screen.getByRole('status')).toHaveTextContent('No matches');
		expect(
			screen.getByRole('button', { name: 'Previous match' }),
		).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Next match' })).toBeDisabled();
	});

	it('says when the result set was cut off at the limit', () => {
		const full = Array.from({ length: 50 }, (_, index) =>
			match(index * 100, 'needle'),
		);
		renderSearch({ query: 'needle', matches: full, activeMatch: 0, limit: 50 });

		expect(screen.getByText('Showing the first 50 matches.')).toBeVisible();
	});

	it('does not claim a cut-off when every match came back', () => {
		renderSearch({ query: 'needle', matches, activeMatch: 0, limit: 50 });

		expect(screen.queryByText(/Showing the first/)).not.toBeInTheDocument();
	});

	it('shows the backend error instead of a count', () => {
		renderSearch({
			query: 'needle',
			matches: [],
			error: 'This document has no readable text',
		});

		expect(screen.getByRole('alert')).toHaveTextContent(
			'This document has no readable text',
		);
		expect(screen.queryByRole('status')).not.toBeInTheDocument();
	});

	it('clears immediately, without a find', async () => {
		const { handlers } = renderSearch({
			query: 'needle',
			matches,
			activeMatch: 0,
		});

		await fireEvent.click(screen.getByRole('button', { name: 'Clear find' }));

		expect(handlers.onclear).toHaveBeenCalledTimes(1);
		expect(handlers.onfind).not.toHaveBeenCalled();
		expect(
			screen.getByRole('textbox', { name: 'Find in document' }),
		).toHaveValue('');
	});

	it('clears a half-typed find without searching for it', async () => {
		const { handlers } = renderSearch();
		const input = screen.getByRole('textbox', { name: 'Find in document' });

		await fireEvent.input(input, { target: { value: 'need' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Clear find' }));
		await vi.advanceTimersByTimeAsync(FIND_DEBOUNCE_MS);

		expect(handlers.onfind).not.toHaveBeenCalled();
		expect(handlers.onclear).toHaveBeenCalledTimes(1);
	});

	it('follows a find committed by the page', async () => {
		const { rerender } = renderSearch();

		await rerender({
			query: 'needle',
			matches,
			activeMatch: 0,
			limit: 50,
			error: null,
		});

		expect(
			screen.getByRole('textbox', { name: 'Find in document' }),
		).toHaveValue('needle');
		expect(screen.getByRole('status')).toHaveTextContent('1 of 3');
	});

	it('can be disabled when no text can be read', () => {
		renderSearch({ disabled: true });

		expect(
			screen.getByRole('textbox', { name: 'Find in document' }),
		).toBeDisabled();
	});
});
