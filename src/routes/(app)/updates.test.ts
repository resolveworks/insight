import { createRawSnippet } from 'svelte';
import { expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import type { Channel } from '@tauri-apps/api/core';
import { invalidate } from '$app/navigation';
import type { UpdateProgress, UpdateStatus } from '#lib/api/updates.js';
import Layout from './+layout.svelte';
import { load } from './+layout';
import Collections from './collections/+page.svelte';
import UpdateSettings from './settings/UpdateSettings.svelte';

const status: UpdateStatus = {
	version: '1.0.0',
	supported: true,
	automatic: true,
	available: null,
};
const available = { version: '1.1.0', notes: 'Improved file search.' };

async function startup() {
	const data = await load({ depends: vi.fn() } as unknown as Parameters<
		typeof load
	>[0]);
	return render(Layout, {
		props: {
			params: {},
			data: { provider: null, providerError: null, ...data },
			children: createRawSnippet(() => ({ render: () => '<p>Workspace</p>' })),
		},
	});
}

it('opens the workspace while an automatic check is offline without prompting or installing', async () => {
	const checking = Promise.withResolvers<void>();
	const check = vi.fn(() => checking.promise);
	const install = vi.fn();
	mockIPC((cmd) => {
		if (cmd === 'get_update_status') return status;
		if (cmd === 'check_for_update') return check();
		if (cmd === 'install_update') install();
	});
	await startup();
	expect(screen.getByText('Workspace')).toBeVisible();
	expect(check).toHaveBeenCalledOnce();
	checking.reject(new Error('Offline'));
	await checking.promise.catch(() => {});
	expect(screen.queryByRole('alert')).not.toBeInTheDocument();
	expect(install).not.toHaveBeenCalled();
});

it.each([{ automatic: false }, { supported: false }])(
	'does not contact GitHub on startup with %o',
	async (preference) => {
		const check = vi.fn();
		mockIPC((cmd) => {
			if (cmd === 'get_update_status') return { ...status, ...preference };
			if (cmd === 'check_for_update') check();
		});
		await startup();
		expect(check).not.toHaveBeenCalled();
	},
);

it('offers a link to review an available update from Collections', () => {
	render(Collections, {
		props: {
			params: {},
			data: {
				updates: { ...status, available },
				collections: [],
				progress: [],
				provider: null,
				providerError: null,
			},
		},
	});
	expect(
		screen.getByRole('link', { name: 'Update available' }),
	).toHaveAttribute('href', '/settings#updates');
});

it('allows manual checks after opting out and reports network failures only on request', async () => {
	const user = userEvent.setup();
	let stored = status;
	mockIPC((cmd, args) => {
		if (cmd === 'set_automatic_update_checks')
			stored = { ...status, automatic: (args as { enabled: boolean }).enabled };
		if (cmd === 'check_for_update') throw new Error('Offline');
	});
	const { rerender } = render(UpdateSettings, { props: { status } });
	vi.mocked(invalidate).mockImplementationOnce(async () => {
		await rerender({ status: stored });
	});
	const preference = screen.getByRole('checkbox');
	await user.click(preference);
	expect(invalidate).toHaveBeenCalledWith('app:updates', true);
	expect(preference).not.toBeChecked();
	await user.click(screen.getByRole('button', { name: 'Check for updates' }));
	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Couldn’t check for updates: Offline',
	);
});

it('requires approval of the advertised version, shows progress and allows retry after failed verification', async () => {
	const user = userEvent.setup();
	const transfer = Promise.withResolvers<void>();
	const install = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd !== 'install_update') return;
		const { version, onProgress } = args as {
			version: string;
			onProgress: Channel<UpdateProgress>;
		};
		install(version);
		onProgress.onmessage({ phase: 'downloading', percent: 42 });
		return transfer.promise;
	});
	const { rerender } = render(UpdateSettings, { props: { status } });
	vi.mocked(invalidate).mockImplementationOnce(async () => {
		await rerender({ status: { ...status, available } });
	});
	await user.click(screen.getByRole('button', { name: 'Check for updates' }));
	expect(await screen.findByText(available.notes)).toBeVisible();
	expect(install).not.toHaveBeenCalled();
	const approve = screen.getByRole('button', { name: 'Update and restart' });
	await user.click(approve);
	expect(install).toHaveBeenCalledWith(available.version);
	expect(screen.getByRole('dialog')).toHaveTextContent('42%');
	transfer.reject({ code: 'external_error', message: 'Invalid signature' });
	await waitFor(() =>
		expect(screen.queryByRole('dialog')).not.toBeInTheDocument(),
	);
	expect(screen.getByRole('alert')).toHaveTextContent('Invalid signature');
	expect(approve).toBeEnabled();
});
