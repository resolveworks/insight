import { describe, it, expect } from 'vitest';
import {
	documentName,
	formatBytes,
	formatUnitCount,
	formatTimestamp,
	shortenId,
} from './format';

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

describe('formatBytes', () => {
	it('shows the input bound in the largest readable binary unit', () => {
		expect(formatBytes(512 * 1024 * 1024)).toBe('512 MB');
	});

	it('keeps one decimal for small fractional units', () => {
		expect(formatBytes(1536)).toBe('1.5 KB');
	});

	it('formats bytes without a fraction', () => {
		expect(formatBytes(0)).toBe('0 B');
	});

	it('rejects an impossible byte count', () => {
		expect(() => formatBytes(-1)).toThrow('Cannot format -1 bytes');
	});
});

describe('formatUnitCount', () => {
	it.each([
		['page', 1, '1 page'],
		['page', 12, '12 pages'],
		['slide', 3, '3 slides'],
		['sheet', 2, '2 sheets'],
	] as const)('names %s units', (kind, total, expected) => {
		expect(formatUnitCount({ kind, total })).toBe(expected);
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
