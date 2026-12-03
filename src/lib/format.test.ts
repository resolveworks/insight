import { describe, it, expect } from 'vitest';
import { documentName, formatTimestamp, shortenId } from './format';

describe('shortenId', () => {
	it('leaves an id shorter than the limit unchanged', () => {
		expect(shortenId('abc')).toBe('abc');
	});

	it('leaves an id of exactly the limit unchanged', () => {
		expect(shortenId('abcdefgh')).toBe('abcdefgh');
	});

	it('truncates a longer id to the limit and appends an ellipsis', () => {
		expect(shortenId('abcdefghijklmnop')).toBe('abcdefgh…');
	});
});

describe('documentName', () => {
	it('uses the imported basename', () => {
		expect(documentName('abcdefghijkl', 'report.pdf')).toBe('report.pdf');
	});

	it('names a known document whose membership has not arrived', () => {
		expect(documentName('abcdefghijkl', null)).toBe('Document abcdefgh…');
	});
});

describe('formatTimestamp', () => {
	it('formats an ISO timestamp in the user’s locale', () => {
		expect(formatTimestamp('2024-01-15T10:30:00Z')).toBe(
			new Intl.DateTimeFormat(undefined, {
				dateStyle: 'medium',
				timeStyle: 'short',
			}).format(new Date('2024-01-15T10:30:00Z')),
		);
	});
});
