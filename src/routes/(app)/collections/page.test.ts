import { describe, it, expect, vi } from 'vitest';
import {
	render,
	screen,
	fireEvent,
	waitFor,
	within,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { goto, invalidate } from '$app/navigation';
import { page } from '$app/state';
import Page from './+page.svelte';
import AppError from '../+error.svelte';
import { load } from './+layout';
import { load as loadCoverage } from './+page';
import {
	importing,
	pipelineProgress,
	searchCoverage,
} from '../../../tests/fixtures/pipeline';
import type { Collection, PipelineProgress } from '#lib/types/documents.js';

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
};

const providerStatus = { family: null, model: null, error: null };

function renderPage(
	collections = [collection],
	progress: PipelineProgress[] = [],
) {
	render(Page, {
		props: {
			params: {},
			data: {
				collections,
				progress,
				provider: { current: null, status: providerStatus },
				providerError: null,
			},
		},
	});
}

describe('Collections loading', () => {
	it('registers its dependency and returns the collection list', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_collections') return [collection];
		});
		const depends = vi.fn();

		const data = (await load({
			depends,
		} as unknown as Parameters<typeof load>[0])) as { collections: unknown[] };

		expect(depends).toHaveBeenCalledWith('app:collections');
		expect(data.collections).toEqual([collection]);
	});
});

describe('Joining a collection', () => {
	async function openJoinDialog(invitation: string) {
		await fireEvent.click(
			screen.getByRole('button', { name: 'Join collection' }),
		);
		const dialog = screen.getByRole('dialog', { name: 'Join collection' });
		await fireEvent.input(
			within(dialog).getByRole('textbox', { name: 'Invitation' }),
			{
				target: { value: invitation },
			},
		);
		return dialog;
	}

	function clickJoin(dialog: HTMLElement) {
		return fireEvent.click(
			within(dialog).getByRole('button', { name: 'Join collection' }),
		);
	}

	it('explains first sync and navigates to the joined collection’s documents', async () => {
		mockIPC((cmd) => {
			if (cmd === 'join_collection') return collection.id;
		});

		renderPage();
		const dialog = await openJoinDialog('invitation-123');
		expect(
			within(dialog).getByRole('textbox', { name: 'Invitation' }),
		).toHaveAccessibleDescription(
			'Both of you must be online for the first sync. If it fails, use the same invitation again.',
		);
		await clickJoin(dialog);

		await waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/collections/col1/documents'),
		);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it('does not navigate or clear the reopened modal when a pending join completes after close', async () => {
		let resolveJoin: ((collectionId: string) => void) | undefined;
		mockIPC((cmd) => {
			if (cmd === 'join_collection')
				return new Promise<string>((resolve) => {
					resolveJoin = resolve;
				});
		});

		renderPage();
		const dialog = await openJoinDialog('invitation-123');
		await clickJoin(dialog);
		expect(
			within(dialog).getByRole('button', { name: 'Joining...' }),
		).toBeDisabled();

		await fireEvent.click(screen.getByRole('button', { name: 'Close dialog' }));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Join collection' }),
		);

		resolveJoin!(collection.id);
		await new Promise((resolve) => setTimeout(resolve, 0));

		expect(goto).not.toHaveBeenCalled();
		const reopened = screen.getByRole('dialog', { name: 'Join collection' });
		expect(
			within(reopened).getByDisplayValue('invitation-123'),
		).toBeInTheDocument();
	});

	it('shows why the collection could not be joined', async () => {
		mockIPC((cmd) => {
			if (cmd === 'join_collection')
				throw { code: 'storage_error', message: 'Invalid invitation' };
		});

		renderPage();
		const dialog = await openJoinDialog('invitation-123');
		await clickJoin(dialog);

		expect(await within(dialog).findByRole('alert')).toHaveTextContent(
			'Failed to join collection: Invalid invitation',
		);
	});
});

describe('Collections landing page', () => {
	it('links to global settings from the header', () => {
		renderPage();

		expect(screen.getByRole('link', { name: 'Settings' })).toHaveAttribute(
			'href',
			'/settings',
		);
	});

	it('offers collection creation in the genuine empty state', () => {
		renderPage([]);

		expect(screen.getByText('No collections yet')).toBeInTheDocument();
		expect(
			screen.getByRole('button', { name: 'Join collection' }),
		).toBeInTheDocument();
		expect(
			screen.getByRole('textbox', { name: 'Collection name' }),
		).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Create' })).toBeInTheDocument();
	});

	it('opens the research workspace from a card', async () => {
		renderPage();

		expect(
			screen.getByRole('heading', { name: 'Climate Research' }),
		).toBeInTheDocument();
		const workspaceLink = screen.getByRole('link', {
			name: /Climate Research/,
		});
		expect(workspaceLink).toHaveAttribute('href', '/collections/col1');
		expect(screen.getByText('2 documents')).toBeInTheDocument();
	});

	it('shows ongoing imports instead of a changing document count', () => {
		const target = { ...collection, id: 'importing' };
		renderPage([target], [importing(target.id)]);
		expect(screen.getByText('Importing files…')).toBeVisible();
		expect(screen.queryByText('2 documents')).not.toBeInTheDocument();
	});

	it('shows counts only for collections with a complete filename listing on first open', async () => {
		const checking = {
			...collection,
			id: 'checking',
			name: 'Checking documents',
		};
		const syncing = { ...collection, id: 'syncing', name: 'Syncing documents' };
		const textOnly = { ...collection, id: 'text-only', name: 'Updating text' };
		mockIPC(
			(cmd) => {
				if (cmd === 'get_pipeline_progress')
					return [
						pipelineProgress(checking.id, {
							search: searchCoverage({ catalog: 'checking' }),
						}),
						pipelineProgress(syncing.id, {
							search: searchCoverage({ unnamed: 1 }),
						}),
						pipelineProgress(textOnly.id, {
							search: searchCoverage({ evidence: 'updating' }),
						}),
					];
			},
			{ shouldMockEvents: true },
		);

		const { progress } = await loadCoverage();
		renderPage([checking, syncing, textOnly, collection], progress);
		expect(
			screen.getByRole('link', { name: 'Checking documents' }),
		).not.toHaveTextContent('2 documents');
		expect(
			screen.getByRole('link', { name: 'Syncing documents' }),
		).not.toHaveTextContent('2 documents');
		expect(
			screen.getByRole('link', { name: /Updating text/ }),
		).toHaveTextContent('2 documents');
		expect(
			screen.getByRole('link', { name: /Climate Research/ }),
		).toHaveTextContent('2 documents');
	});

	it('shows a pending collection waiting for its first sync', () => {
		renderPage([{ ...collection, name: null, document_count: 0 }]);

		expect(
			screen.getByRole('heading', { name: 'Shared collection col1' }),
		).toBeInTheDocument();
		expect(screen.getByText('Waiting for first sync')).toBeInTheDocument();
		expect(screen.queryByText('0 documents')).not.toBeInTheDocument();
	});

	it('shows a collection list load failure and retries it', async () => {
		page.status = 500;
		page.error = { message: 'disk unavailable', status: 500 };

		render(AppError);

		expect(
			screen.getByText('Failed to load collections: disk unavailable'),
		).toBeInTheDocument();

		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));

		expect(invalidate).toHaveBeenLastCalledWith('app:collections', true);
	});
});

describe('Collection creation', () => {
	it('shows why creation failed and clears the alert when retried', async () => {
		const retry = Promise.withResolvers<Collection>();
		let attempts = 0;
		mockIPC((cmd) => {
			if (cmd === 'create_collection') {
				if (attempts++ === 0)
					throw { code: 'storage_error', message: 'Disk is full' };
				return retry.promise;
			}
		});

		renderPage();
		const field = screen.getByRole('textbox', { name: 'Collection name' });
		const form = field.closest('form')!;
		async function submit() {
			await fireEvent.input(field, { target: { value: 'New research' } });
			await fireEvent.submit(form);
		}

		await submit();
		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to create collection: Disk is full',
		);
		expect(goto).not.toHaveBeenCalled();

		await submit();
		expect(screen.queryByRole('alert')).not.toBeInTheDocument();
		retry.resolve({ id: 'new1', name: 'New research', document_count: 0 });
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/collections/new1'));
	});

	it('creates one collection when the form is submitted twice', async () => {
		const created: string[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'create_collection') {
				created.push((args as { name: string }).name);
				return { ...collection, id: 'new1', document_count: 0 };
			}
		});

		renderPage();
		const field = screen.getByRole('textbox', { name: 'Collection name' });
		const form = field.closest('form')!;

		await fireEvent.input(field, {
			target: { value: 'Machine Learning' },
		});
		await fireEvent.submit(form);
		await fireEvent.submit(form);

		expect(created).toEqual(['Machine Learning']);
	});
});
