import { describe, it, expect, vi } from 'vitest';
import {
	render,
	screen,
	fireEvent,
	waitFor,
	within,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { goto } from '$app/navigation';
import Page from './+page.svelte';
import { load } from './+page';
import type { CollectionSharingStatus } from '#lib/types/sharing.js';
import type { Collection } from '#lib/types/files.js';

const collection: Collection = {
	id: 'col1',
	name: 'Climate Research',
	file_count: 2,
};

const providerStatus = { family: null, model: null, error: null };

const sharingStatus: CollectionSharingStatus = {
	sync_running: true,
	network: 'online',
	connected_peers: 1,
	known_peers: 3,
	last_sync: {
		peer: 'a1b2c3d4',
		finished_at: '2024-01-15T10:30:00Z',
		entries_received: 4,
		entries_sent: 2,
		error: null,
	},
};

function renderPage(sharing = sharingStatus, activeCollection = collection) {
	render(Page, {
		props: {
			params: { collectionId: 'col1' },
			data: {
				collections: [activeCollection],
				collection: activeCollection,
				provider: { current: null, status: providerStatus },
				providerError: null,
				update: Promise.resolve(null),
				progress: undefined,
				sharing,
			},
		},
	});
}

describe('Collection settings sharing load', () => {
	it('registers its dependency and returns the sharing status', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_collection_sharing_status') return sharingStatus;
		});
		const depends = vi.fn();

		const data = (await load({
			params: { collectionId: 'col1' },
			depends,
		} as unknown as Parameters<typeof load>[0])) as {
			sharing: CollectionSharingStatus;
		};

		expect(depends).toHaveBeenCalledWith('app:sharing');
		expect(data.sharing).toEqual(sharingStatus);
	});
});

describe('Collection settings sharing status', () => {
	it('shows the current sharing status and last successful sync', () => {
		renderPage();

		expect(screen.queryByText('Access')).not.toBeInTheDocument();
		expect(screen.getByText('Sync')).toBeInTheDocument();
		expect(screen.getByText('Running')).toBeInTheDocument();
		expect(screen.getByText('Relays')).toBeInTheDocument();
		expect(screen.getByText('Connected')).toBeInTheDocument();
		expect(
			screen.getByText('1 connected · 3 previously synced'),
		).toBeInTheDocument();

		const finishedAt = new Intl.DateTimeFormat(undefined, {
			dateStyle: 'medium',
			timeStyle: 'short',
		}).format(new Date('2024-01-15T10:30:00Z'));
		expect(screen.getByText(finishedAt, { exact: false })).toBeInTheDocument();
		expect(screen.getByText('a1b2c3d4')).toBeInTheDocument();
		expect(screen.getByText('4 received · 2 sent')).toBeInTheDocument();
	});

	it('shows a not-running, offline, never-synced state', () => {
		renderPage({
			...sharingStatus,
			sync_running: false,
			network: 'offline',
			connected_peers: 0,
			known_peers: 2,
			last_sync: null,
		});

		expect(screen.getByText('Not running')).toBeInTheDocument();
		expect(screen.getByText('Disconnected')).toBeInTheDocument();
		expect(
			screen.getByText('0 connected · 2 previously synced'),
		).toBeInTheDocument();
		expect(
			screen.getByText('No sync completed since startup'),
		).toBeInTheDocument();
	});

	it('shows that the relay connection is being established', () => {
		renderPage({
			...sharingStatus,
			network: 'connecting',
		});

		expect(screen.getByText('Relays')).toBeInTheDocument();
		expect(screen.getByText('Connecting')).toBeInTheDocument();
	});

	it('shows the error when the last sync failed', () => {
		renderPage({
			...sharingStatus,
			last_sync: {
				...sharingStatus.last_sync!,
				error: 'connection reset',
			},
		});

		expect(
			screen.getByText('Sync failed: connection reset'),
		).toBeInTheDocument();
		expect(screen.queryByText('4 received · 2 sent')).not.toBeInTheDocument();
	});
});

describe('Collection settings actions', () => {
	it('creates an invitation and explains what it grants', async () => {
		mockIPC((cmd) => {
			if (cmd === 'share_collection') return 'invitation-123';
		});

		renderPage();
		expect(
			screen.getByText(/Collaborators can’t see your conversations/),
		).toBeInTheDocument();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);

		const dialog = screen.getByRole('dialog', { name: 'Share collection' });
		expect(
			await within(dialog).findByText('invitation-123'),
		).toBeInTheDocument();
		expect(dialog).toHaveTextContent(
			'Anyone with this invitation can view and change all files, including those in Trash. Access cannot be revoked.',
		);
		expect(dialog).toHaveTextContent(
			'Both of you must be online for the first sync.',
		);
	});

	it('copies the invitation to the clipboard', async () => {
		const writeText = vi.fn(async () => {});
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText },
			configurable: true,
		});
		mockIPC((cmd) => {
			if (cmd === 'share_collection') return 'invitation-123';
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Copy' }));

		expect(writeText).toHaveBeenCalledWith('invitation-123');
		expect(
			await screen.findByRole('button', { name: 'Copied!' }),
		).toBeInTheDocument();
	});

	it('reports why an invitation could not be created', async () => {
		mockIPC((cmd) => {
			if (cmd === 'share_collection')
				throw { code: 'sharing', message: 'relay unavailable' };
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);

		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to create invitation: relay unavailable',
		);
	});

	it('ignores a share request that fails after the modal was reopened', async () => {
		const requests: {
			resolve: (invitation: string) => void;
			reject: (error: unknown) => void;
		}[] = [];

		mockIPC((cmd) => {
			if (cmd === 'share_collection')
				return new Promise((resolve, reject) => {
					requests.push({ resolve, reject });
				});
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);
		await fireEvent.click(screen.getByRole('button', { name: 'Close dialog' }));
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);

		requests[0].reject({ code: 'sharing', message: 'relay unavailable' });
		requests[1].resolve('invitation-123');

		expect(await screen.findByText('invitation-123')).toBeInTheDocument();
		expect(screen.queryByRole('alert')).not.toBeInTheDocument();
	});

	it('tells the user to copy manually when the clipboard rejects', async () => {
		Object.defineProperty(navigator, 'clipboard', {
			value: {
				writeText: vi.fn(async () => {
					throw new Error('not permitted');
				}),
			},
			configurable: true,
		});
		mockIPC((cmd) => {
			if (cmd === 'share_collection') return 'invitation-123';
		});

		renderPage();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Create invitation' }),
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Copy' }));

		expect(await screen.findByRole('alert')).toHaveTextContent(
			"Couldn't copy the invitation. Select it and copy it manually.",
		);
		expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument();
	});

	it('names a pending collection after its id in the removal confirmation', async () => {
		renderPage(sharingStatus, { ...collection, name: null });

		await fireEvent.click(
			screen.getByRole('button', { name: 'Remove collection' }),
		);

		expect(
			screen.getByRole('dialog', { name: 'Remove collection' }),
		).toHaveTextContent('Remove "Shared collection col1" from Insight?');
	});

	it('shows why removal failed and clears the alert when retried', async () => {
		const retry = Promise.withResolvers<void>();
		let attempts = 0;
		mockIPC((cmd) => {
			if (cmd === 'remove_collection') {
				if (attempts++ === 0)
					throw { code: 'storage_error', message: 'Disk is read-only' };
				return retry.promise;
			}
		});

		renderPage();
		async function confirmRemoval() {
			await fireEvent.click(
				screen.getByRole('button', { name: 'Remove collection' }),
			);
			const dialog = screen.getByRole('dialog', { name: 'Remove collection' });
			await fireEvent.click(
				within(dialog).getByRole('button', { name: 'Remove collection' }),
			);
		}

		await confirmRemoval();
		expect(await screen.findByRole('alert')).toHaveTextContent(
			'Failed to remove collection: Disk is read-only',
		);
		expect(goto).not.toHaveBeenCalled();

		await confirmRemoval();
		expect(screen.queryByRole('alert')).not.toBeInTheDocument();
		retry.resolve();
		await waitFor(() => expect(goto).toHaveBeenCalledWith('/collections'));
	});

	it('explains what removal affects and returns to the collection list', async () => {
		const removed: unknown[] = [];
		mockIPC((cmd, payload) => {
			if (cmd === 'remove_collection') {
				removed.push(payload);
				return undefined;
			}
		});

		renderPage();
		expect(
			screen.getByText(/Stored file data remains on disk/),
		).toBeInTheDocument();
		await fireEvent.click(
			screen.getByRole('button', { name: 'Remove collection' }),
		);

		const dialog = await screen.findByRole('dialog', {
			name: 'Remove collection',
		});
		expect(dialog).toHaveTextContent(
			'Remove "Climate Research" from Insight? This permanently deletes your local conversations in this collection. Other people’s copies are unaffected.',
		);

		await fireEvent.click(
			within(dialog).getByRole('button', { name: 'Remove collection' }),
		);

		await waitFor(() => expect(goto).toHaveBeenCalledWith('/collections'));
		expect(removed).toEqual([{ collectionId: 'col1' }]);
	});
});
