import { expect, it } from 'vitest';
import { createRawSnippet } from 'svelte';
import { render, screen } from '@testing-library/svelte';
import { emit } from '@tauri-apps/api/event';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import { pipelineProgress } from './tests/fixtures/pipeline';
import { init } from './hooks.client';
import { flushRefreshes } from '#lib/invalidation.js';
import Layout from './routes/(app)/+layout.svelte';

it('retains backend changes during the first load and refreshes each dependency once', async () => {
	mockIPC(() => null, { shouldMockEvents: true });
	await init();
	await emit('collection-invalidated', { collection_id: 'peer' });
	await emit('sharing-status-changed', { namespace: 'peer' });
	await emit('pipeline-progress', pipelineProgress('import'));
	expect(invalidate).not.toHaveBeenCalled();

	await flushRefreshes();
	expect(invalidate).toHaveBeenCalledTimes(4);
	for (const key of [
		'app:collections',
		'app:collection:peer',
		'app:collection:import',
		'app:sharing',
	]) {
		expect(invalidate).toHaveBeenCalledWith(key, true);
	}
});

it('offers a retry instead of opening a workspace without live updates', async () => {
	mockIPC(() => {
		throw new Error('Registration failed');
	});
	await init();
	render(Layout, {
		props: {
			params: {},
			data: { provider: null, providerError: null, updateError: 'Unavailable' },
			children: createRawSnippet(() => ({ render: () => '<p>Workspace</p>' })),
		},
	});
	expect(screen.getByRole('alert')).toHaveTextContent(
		'Could not start live updates: Registration failed',
	);
	expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
	expect(screen.queryByText('Workspace')).not.toBeInTheDocument();
});
