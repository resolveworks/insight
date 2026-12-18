import { describe, it, expect, vi } from 'vitest';
import {
	render,
	screen,
	fireEvent,
	waitFor,
	within,
} from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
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
	reextracting,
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
			within(dialog).getByRole('button', { name: 'Joining…' }),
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
			screen.getByRole('button', { name: 'Create collection' }),
		).toBeEnabled();
		expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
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

	it.each([
		['Importing files…', importing('importing')],
		['Re-extracting documents…', reextracting('reextracting')],
	])('shows %s instead of the document list status', (label, activity) => {
		const target = { ...collection, id: activity.collection_id };
		renderPage(
			[target],
			[{ ...activity, search: searchCoverage({ catalog: 'updating' }) }],
		);
		expect(screen.getByText(label)).toBeVisible();
		expect(
			screen.queryByText('Updating the document list…'),
		).not.toBeInTheDocument();
		expect(screen.queryByText('2 documents')).not.toBeInTheDocument();
	});

	it('explains unavailable counts per collection on first open', async () => {
		const cases = [
			['checking', { catalog: 'checking' }, 'Checking the document list…'],
			['updating', { catalog: 'updating' }, 'Updating the document list…'],
			[
				'incomplete',
				{ catalog: 'incomplete' },
				'The document list may be incomplete or out of date.',
			],
			[
				'syncing',
				{ unnamed: 1 },
				'Waiting for filenames to sync for 1 document.',
			],
			['text', { evidence: 'updating' }, '2 documents'],
		] as const;
		mockIPC(
			(cmd) => {
				if (cmd === 'get_pipeline_progress')
					return cases.map(([id, search]) =>
						pipelineProgress(id, { search: searchCoverage(search) }),
					);
			},
			{ shouldMockEvents: true },
		);
		const { progress } = await loadCoverage();
		renderPage(
			cases.map(([id]) => ({ ...collection, id, name: id })),
			progress,
		);
		for (const [id, , label] of cases) {
			expect(
				screen.getByRole('link', { name: `${id} ${label}` }),
			).toBeVisible();
		}
	});

	it('shows a pending collection waiting for its first sync', () => {
		const target = {
			...collection,
			id: 'pending',
			name: null,
			document_count: 0,
		};
		renderPage(
			[target],
			[pipelineProgress(target.id, { search: searchCoverage({ unnamed: 1 }) })],
		);

		expect(
			screen.getByRole('heading', { name: 'Shared collection pending' }),
		).toBeInTheDocument();
		expect(screen.getByText('Waiting for first sync')).toBeInTheDocument();
		expect(
			screen.queryByText('Waiting for filenames to sync for 1 document.'),
		).not.toBeInTheDocument();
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
	async function openCreateDialog() {
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create collection' }),
		);
		return within(screen.getByRole('dialog', { name: 'Create collection' }));
	}

	it('keeps the name on failure and opens Documents after a successful retry', async () => {
		const retry = Promise.withResolvers<Collection>();
		let attempts = 0;
		mockIPC((cmd) => {
			if (cmd === 'create_collection') {
				if (attempts++ === 0)
					throw { code: 'storage_error', message: 'Disk is full' };
				return retry.promise;
			}
		});

		renderPage([]);
		const user = userEvent.setup();
		const dialog = await openCreateDialog();
		const field = dialog.getByRole('textbox', { name: 'Collection name' });
		const create = dialog.getByRole('button', { name: 'Create collection' });
		expect(create).toBeDisabled();
		await user.type(field, 'New research{Enter}');
		expect(await dialog.findByRole('alert')).toHaveTextContent(
			'Failed to create collection: Disk is full',
		);
		expect(field).toHaveValue('New research');
		expect(create).toBeEnabled();
		expect(goto).not.toHaveBeenCalled();

		await user.click(create);
		expect(dialog.queryByRole('alert')).not.toBeInTheDocument();
		expect(dialog.getByRole('button', { name: 'Creating…' })).toBeDisabled();
		retry.resolve({ id: 'new1', name: 'New research', document_count: 0 });
		await waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/collections/new1/documents'),
		);
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it('creates one collection on repeated Enter without interrupting a later dialog', async () => {
		const created = Promise.withResolvers<Collection>();
		const ipc = vi.fn((cmd) => {
			if (cmd === 'create_collection') return created.promise;
		});
		mockIPC(ipc);
		renderPage();
		const user = userEvent.setup();
		const dialog = await openCreateDialog();
		const field = dialog.getByRole('textbox', { name: 'Collection name' });
		await user.type(field, '   ');
		expect(
			dialog.getByRole('button', { name: 'Create collection' }),
		).toBeDisabled();
		await user.type(field, 'City spending  {Enter}{Enter}');
		expect(ipc).toHaveBeenCalledExactlyOnceWith('create_collection', {
			name: 'City spending',
		});
		await user.click(dialog.getByRole('button', { name: 'Close' }));
		await user.click(screen.getByRole('button', { name: 'Join collection' }));
		created.resolve({ id: 'new1', name: 'City spending', document_count: 0 });
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:collections', true),
		);
		expect(goto).not.toHaveBeenCalled();
		expect(
			screen.getByRole('dialog', { name: 'Join collection' }),
		).toBeVisible();
	});

	it('discards a cancelled name without creating a collection', async () => {
		const ipc = vi.fn();
		mockIPC(ipc);
		renderPage();
		const dialog = await openCreateDialog();
		await fireEvent.input(dialog.getByRole('textbox'), {
			target: { value: 'Draft' },
		});
		await fireEvent.click(dialog.getByRole('button', { name: 'Cancel' }));
		const reopened = await openCreateDialog();
		expect(reopened.getByRole('textbox')).toHaveValue('');
		expect(ipc).not.toHaveBeenCalled();
	});
});
