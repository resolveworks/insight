import { describe, it, expect, beforeAll, vi } from 'vitest';
import { invalidate } from '$app/navigation';
import { navigating } from '$app/state';
import {
	flushPipelineRefreshes,
	observePipelineProgress,
	startInvalidationListeners,
} from './invalidation';
import type { PipelineProgress } from './types/documents';

type EventListener = (event: { payload: unknown }) => void;
const listeners = new Map<string, EventListener>();

vi.mock('@tauri-apps/api/event', () => ({
	listen: vi.fn(async (name: string, cb: EventListener) => {
		listeners.set(name, cb);
		return () => listeners.delete(name);
	}),
}));

function emit(name: string, payload: unknown) {
	listeners.get(name)!({ payload });
}

function activeImport(
	collectionId: string,
): PipelineProgress & { import: NonNullable<PipelineProgress['import']> } {
	return {
		collection_id: collectionId,
		revision: 1,
		active: true,
		import: {
			id: 1,
			total: 500,
			done: 0,
			active: true,
			searchable: false,
			failed_to_import: 0,
			failed_to_index: 0,
			reading: null,
		},
	};
}

beforeAll(async () => {
	await startInvalidationListeners();
	flushPipelineRefreshes();
});

describe('Backend invalidation signals', () => {
	it('re-reads a collection and the collection list after a peer change', () => {
		emit('collection-invalidated', { collection_id: 'col1' });

		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('refreshes at first availability, once per import even when the new period’s first event is already searchable', () => {
		const progress = activeImport('col2');
		emit('pipeline-progress', progress);
		emit('pipeline-progress', {
			...progress,
			revision: 2,
			import: {
				...progress.import,
				reading: { name: 'scan.pdf', pages_read: 38 },
			},
		});
		expect(invalidate).not.toHaveBeenCalled();

		const searchable = {
			...progress,
			revision: 3,
			import: { ...progress.import, done: 1, searchable: true },
		};
		emit('pipeline-progress', searchable);
		emit('pipeline-progress', {
			...searchable,
			revision: 4,
			import: { ...searchable.import, done: 300, total: 505 },
		});
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col2');
		expect(invalidate).toHaveBeenCalledTimes(2);

		// The end of one period and the start of the next need not both arrive.
		emit('pipeline-progress', {
			...searchable,
			revision: 20,
			import: { ...searchable.import, id: 2 },
		});
		expect(invalidate).toHaveBeenCalledTimes(4);
	});

	it('catches a missed availability event from a layout read while the import is still running', () => {
		const progress = activeImport('col5');
		emit('pipeline-progress', progress);
		const searchable = {
			...progress,
			revision: 2,
			import: { ...progress.import, searchable: true, done: 1 },
		};
		observePipelineProgress(searchable);
		emit('pipeline-progress', { ...searchable, revision: 3 });

		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col5');
		expect(invalidate).toHaveBeenCalledTimes(2);
	});

	it('refreshes from a layout read even if the only snapshot seen is a retained terminal import', () => {
		const progress = activeImport('col3');
		const retained = {
			...progress,
			revision: 2,
			active: false,
			import: {
				...progress.import,
				active: false,
				done: 500,
				searchable: true,
			},
		};
		observePipelineProgress(retained);
		emit('pipeline-progress', retained);
		observePipelineProgress(retained);
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col3');
		expect(invalidate).toHaveBeenCalledTimes(2);
	});

	it('waits for navigation to commit before refreshing and ignores stale idle events', () => {
		const progress = {
			collection_id: 'col4',
			revision: 2,
			active: true,
			import: null,
		};
		emit('pipeline-progress', progress);
		emit('pipeline-progress', { ...progress, revision: 1, active: false });
		expect(invalidate).not.toHaveBeenCalled();

		navigating.type = 'link';
		emit('pipeline-progress', { ...progress, revision: 3, active: false });
		expect(invalidate).not.toHaveBeenCalled();
		navigating.type = null;
		flushPipelineRefreshes();
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col4');
		expect(invalidate).toHaveBeenCalledTimes(2);
	});

	it.each(['col1', null])(
		're-reads sharing status for sharing change %s',
		(namespace) => {
			emit('sharing-status-changed', { namespace });

			expect(invalidate).toHaveBeenCalledWith('app:sharing');
		},
	);
});
