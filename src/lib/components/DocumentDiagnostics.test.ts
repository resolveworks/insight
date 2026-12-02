import { describe, it, expect, afterEach } from 'vitest';
import { render, cleanup, screen } from '@testing-library/svelte';
import DocumentDiagnostics from './DocumentDiagnostics.svelte';
import type { Diagnostics } from '#lib/types/documents.js';

function diagnostics(overrides: Diagnostics = {}): Diagnostics {
	return {
		method: 'mixed',
		warnings: [{ source: 'layout', message: 'Two columns were read as one' }],
		ocr_failures: [
			{ page: 4, error: 'tesseract could not read the page', recovered: false },
			{ page: 5, error: 'low confidence', recovered: true },
		],
		...overrides,
	};
}

afterEach(() => {
	cleanup();
});

describe('DocumentDiagnostics', () => {
	it('says how the text was produced', () => {
		render(DocumentDiagnostics, {
			props: { diagnostics: diagnostics({ method: 'ocr' }) },
		});

		expect(
			screen.getByText('The text was read from images with OCR.'),
		).toBeVisible();
	});

	it('names each warning with the stage that raised it', () => {
		render(DocumentDiagnostics, {
			props: { diagnostics: diagnostics() },
		});

		expect(screen.getByText(/Two columns were read as one/)).toBeVisible();
		expect(screen.getByText('(layout)')).toBeVisible();
	});

	it('names the pages OCR could not read, and whether content was recovered', () => {
		render(DocumentDiagnostics, {
			props: { diagnostics: diagnostics() },
		});

		expect(screen.getByText(/Page 4:/)).toBeVisible();
		expect(screen.getByText(/tesseract could not read the page/)).toBeVisible();
		expect(screen.getByText(/Page 5:/)).toBeVisible();
		expect(screen.getByText(/content recovered another way/)).toBeVisible();
	});

	it('shows nothing when the extractor reported nothing', () => {
		const { container } = render(DocumentDiagnostics, {
			props: { diagnostics: {} },
		});

		expect(container.querySelector('*')).toBeNull();
	});

	it('shows the warnings even when the method is unknown', () => {
		render(DocumentDiagnostics, {
			props: {
				diagnostics: diagnostics({
					method: undefined,
					ocr_failures: [],
				}),
			},
		});

		expect(screen.getByText(/Two columns were read as one/)).toBeVisible();
		expect(
			screen.queryByText('How this text was produced'),
		).toBeInTheDocument();
	});
});
