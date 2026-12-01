import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, cleanup } from '@testing-library/svelte';
import DocumentText from './DocumentText.svelte';
import type { TextSegment } from '#lib/types/documents.js';

function plain(text: string): TextSegment {
	return { text, highlight: false };
}

function highlighted(text: string): TextSegment {
	return { text, highlight: true };
}

beforeEach(() => {
	Element.prototype.scrollIntoView = vi.fn();
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

describe('DocumentText', () => {
	it('renders the backend segments verbatim, in order', () => {
		const segments = [
			plain('Der Bericht '),
			highlighted('sagt „nein“'),
			plain(' zum Plan.'),
		];
		const { container } = render(DocumentText, { props: { segments } });

		expect(container.querySelector('pre')?.textContent).toBe(
			'Der Bericht sagt „nein“ zum Plan.',
		);
	});

	it('marks the run the backend highlighted and leaves the rest plain', () => {
		const segments = [plain('before '), highlighted('quoted'), plain(' after')];
		const { container } = render(DocumentText, { props: { segments } });

		const marks = container.querySelectorAll('mark');
		expect(marks).toHaveLength(1);
		expect(marks[0]).toHaveAttribute('data-highlight', 'true');
		expect(marks[0]).toHaveTextContent('quoted');
		expect(container.querySelectorAll('mark mark')).toHaveLength(0);
	});

	it('renders a window without a cited run without marking anything', () => {
		const segments = [plain('no citation here')];
		const { container } = render(DocumentText, { props: { segments } });

		expect(container.querySelectorAll('mark')).toHaveLength(0);
		expect(container.querySelector('pre')?.textContent).toBe(
			'no citation here',
		);
	});

	it('shows characters beyond the basic plane exactly as the backend sliced them', () => {
		const segments = [plain('😀 '), highlighted('β'), plain(' 😀 e\u0301')];
		const { container } = render(DocumentText, { props: { segments } });

		expect(container.querySelector('pre')?.textContent).toBe('😀 β 😀 e\u0301');
		expect(container.querySelector('mark')?.textContent).toBe('β');
	});

	it('shows markup the document contains as text, not as markup', () => {
		const segments = [plain('<b>not bold</b> & <script>')];
		const { container } = render(DocumentText, { props: { segments } });

		expect(container.querySelector('pre')?.textContent).toBe(
			'<b>not bold</b> & <script>',
		);
		expect(container.querySelector('b')).toBeNull();
	});

	it('scrolls the highlighted run into view when it changes', async () => {
		const scrollIntoView = vi.spyOn(Element.prototype, 'scrollIntoView');
		const segments = [plain('one '), highlighted('two'), plain(' three')];

		const { container, rerender } = render(DocumentText, {
			props: { segments },
		});
		expect(scrollIntoView.mock.instances.at(-1)).toBe(
			container.querySelector('mark'),
		);

		await rerender({
			segments: [plain('moved '), highlighted('later'), plain(' text')],
		});

		expect(scrollIntoView.mock.instances.at(-1)).toBe(
			container.querySelector('mark'),
		);
		expect(scrollIntoView).toHaveBeenLastCalledWith({ block: 'center' });
	});
});
