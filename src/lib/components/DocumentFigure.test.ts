import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, cleanup, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { tick } from 'svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import DocumentFigure from './DocumentFigure.svelte';
import type { FigureHandle, UnitSet } from '#lib/types/documents.js';

const pages: UnitSet = { kind: 'page', total: 4 };

const figure: FigureHandle = { occurrence: 0, mime: 'image/png', unit: 2 };

const otherFigure: FigureHandle = { occurrence: 1, mime: 'image/jpeg' };

interface FigureOptions {
	figure?: FigureHandle;
	revision?: string;
}

function renderFigure(options: FigureOptions = {}) {
	return render(DocumentFigure, {
		props: {
			collectionId: 'col1',
			documentId: 'doc1',
			revision: options.revision ?? 'rev-1',
			figure: options.figure ?? figure,
			units: pages,
		},
	});
}

function figureProps(options: FigureOptions = {}) {
	return {
		collectionId: 'col1',
		documentId: 'doc1',
		revision: options.revision ?? 'rev-1',
		figure: options.figure ?? figure,
		units: pages,
	};
}

/** The bytes each figure read returned, so the media type can be checked. */
let created: Blob[] = [];

function servBytes(bytes: number[] = [1, 2, 3]) {
	const calls: unknown[] = [];
	mockIPC((cmd, payload) => {
		if (cmd !== 'get_document_figure') return;
		calls.push(payload);
		return new Uint8Array(bytes).buffer;
	});
	return calls;
}

interface Pending {
	calls: unknown[];
	/** The unresolved reads, one per call, in the order they were made. */
	reads: Array<{
		resolve: (bytes?: number[]) => void;
		reject: (error: unknown) => void;
	}>;
}

/**
 * Hold every figure read open until the test answers it, so a response can be
 * delivered after the reader moved on or left.
 */
function holdReads(): Pending {
	const calls: unknown[] = [];
	const reads: Pending['reads'] = [];
	mockIPC((cmd, payload) => {
		if (cmd !== 'get_document_figure') return;
		calls.push(payload);
		return new Promise<ArrayBuffer>((resolve, reject) => {
			reads.push({
				resolve: (bytes = [1, 2, 3]) => resolve(new Uint8Array(bytes).buffer),
				reject,
			});
		});
	});
	return { calls, reads };
}

/** Let the awaited response and everything it writes reach the DOM. */
async function settle(): Promise<void> {
	for (let step = 0; step < 8; step += 1) await Promise.resolve();
	await tick();
}

beforeEach(() => {
	created = [];
	URL.createObjectURL = vi.fn((blob: Blob | MediaSource) => {
		created.push(blob as Blob);
		return `blob:figure-${created.length}`;
	});
	URL.revokeObjectURL = vi.fn();
});

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

describe('DocumentFigure', () => {
	it('reads nothing until the figure is asked for', () => {
		const calls = servBytes();

		renderFigure();

		expect(calls).toHaveLength(0);
		expect(screen.getByRole('button', { name: 'Show figure 1' })).toBeVisible();
		expect(screen.getByText(/Figure 1 · image\/png · Page 2/)).toBeVisible();
	});

	it('loads the bytes with the media type the handle names', async () => {
		const calls = servBytes();
		renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);

		const image = await screen.findByRole('img', { name: 'Figure 1' });
		expect(image).toHaveAttribute('src', 'blob:figure-1');
		expect(calls).toEqual([
			{
				collectionId: 'col1',
				documentId: 'doc1',
				revision: 'rev-1',
				occurrence: 0,
			},
		]);
		expect(created).toHaveLength(1);
		expect(created[0].type).toBe('image/png');
	});

	it('releases the previous bytes when the page shows another figure', async () => {
		servBytes();
		const { rerender } = renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		await screen.findByRole('img', { name: 'Figure 1' });

		await rerender(figureProps({ figure: otherFigure }));

		expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:figure-1');
		expect(screen.queryByRole('img')).not.toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Show figure 2' })).toBeVisible();
		expect(screen.getByText(/Figure 2 · image\/jpeg/)).toBeVisible();
	});

	it('releases the bytes when the reader leaves', async () => {
		servBytes();
		const { unmount } = renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		await screen.findByRole('img', { name: 'Figure 1' });

		unmount();

		expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:figure-1');
	});

	it('creates no bytes for a read that was in flight when the reader left', async () => {
		const pending = holdReads();
		const { unmount } = renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		expect(pending.reads).toHaveLength(1);

		unmount();
		pending.reads[0].resolve();
		await settle();

		expect(created).toHaveLength(0);
		expect(URL.revokeObjectURL).not.toHaveBeenCalled();
	});

	it('abandons a read for a figure the page no longer shows, and can read the new one', async () => {
		const pending = holdReads();
		const { rerender } = renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		await rerender(figureProps({ figure: otherFigure }));

		pending.reads[0].resolve();
		await settle();

		expect(created).toHaveLength(0);
		expect(screen.queryByRole('img')).not.toBeInTheDocument();
		const next = screen.getByRole('button', { name: 'Show figure 2' });
		expect(next).toBeEnabled();

		await userEvent.click(next);
		expect(pending.reads).toHaveLength(2);
		expect(pending.calls[1]).toEqual({
			collectionId: 'col1',
			documentId: 'doc1',
			revision: 'rev-1',
			occurrence: 1,
		});

		pending.reads[1].resolve();
		await settle();

		expect(
			await screen.findByRole('img', { name: 'Figure 2' }),
		).toHaveAttribute('src', 'blob:figure-1');
		expect(created).toHaveLength(1);
		expect(created[0].type).toBe('image/jpeg');
	});

	it('does not show an abandoned read’s failure against another figure', async () => {
		const pending = holdReads();
		const { rerender } = renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		await rerender(figureProps({ figure: otherFigure }));

		pending.reads[0].reject({ code: 'stale_revision', message: 'rev-0' });
		await settle();

		expect(screen.queryByRole('alert')).not.toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Show figure 2' })).toBeEnabled();
	});

	it('says when a figure has not downloaded yet', async () => {
		mockIPC(() => {
			throw { code: 'waiting_for_content', message: 'not downloaded' };
		});
		renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);

		expect(await screen.findByRole('alert')).toHaveTextContent(
			'This figure has not downloaded yet.',
		);
		expect(created).toHaveLength(0);
	});

	it('says when a figure belongs to older evidence', async () => {
		mockIPC(() => {
			throw { code: 'stale_revision', message: 'rev-0 is no longer current' };
		});
		renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);

		expect(await screen.findByRole('alert')).toHaveTextContent(
			'This figure belongs to an older version of the document.',
		);
	});

	it('says a figure is too large to show', async () => {
		mockIPC(() => {
			throw {
				code: 'figure_too_large',
				message: 'figure is 90000000 bytes, larger than the bound',
			};
		});
		renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);

		expect(await screen.findByRole('alert')).toHaveTextContent(
			'This figure is too large to show here.',
		);
	});

	it('lets the reader ask again after a figure read failed', async () => {
		let answer: 'fail' | 'succeed' = 'fail';
		const calls: unknown[] = [];
		mockIPC((cmd, payload) => {
			if (cmd !== 'get_document_figure') return;
			calls.push(payload);
			if (answer === 'fail') throw { code: 'storage_error', message: 'gone' };
			return new Uint8Array([1]).buffer;
		});
		renderFigure();

		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);
		expect(await screen.findByRole('alert')).toBeVisible();

		answer = 'succeed';
		await userEvent.click(
			screen.getByRole('button', { name: 'Show figure 1' }),
		);

		expect(await screen.findByRole('img', { name: 'Figure 1' })).toBeVisible();
		expect(screen.queryByRole('alert')).not.toBeInTheDocument();
		expect(calls).toHaveLength(2);
		expect(created).toHaveLength(1);
	});
});
