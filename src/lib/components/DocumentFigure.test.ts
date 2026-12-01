import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, cleanup, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import DocumentFigure from './DocumentFigure.svelte';
import type { FigureHandle, UnitSet } from '#lib/types/documents.js';

const pages: UnitSet = { kind: 'page', total: 4 };

const figure: FigureHandle = { occurrence: 0, mime: 'image/png', unit: 2 };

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

		await rerender({
			collectionId: 'col1',
			documentId: 'doc1',
			revision: 'rev-1',
			figure: { occurrence: 1, mime: 'image/jpeg' },
			units: pages,
		});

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
});
