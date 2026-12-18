import { expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { mockIPC } from '@tauri-apps/api/mocks';
import { load } from './+layout';
import Collections from './collections/+page.svelte';

function startup() {
	const data = load();
	render(Collections, {
		props: {
			params: {},
			data: {
				...data,
				collections: [],
				progress: [],
				provider: null,
				providerError: null,
			},
		},
	});
	return data.update;
}

it('opens Collections without waiting for GitHub or reporting an offline check', async () => {
	const checking = Promise.withResolvers<string>();
	mockIPC(() => checking.promise);
	const result = startup();
	expect(screen.getByRole('heading', { name: 'Collections' })).toBeVisible();
	checking.reject(new Error('Offline'));
	await result;
	expect(screen.queryByRole('alert')).not.toBeInTheDocument();
	expect(screen.queryByText('Update available')).not.toBeInTheDocument();
});

it('lets the user defer, approve and retry the advertised update', async () => {
	const user = userEvent.setup();
	const transfer = Promise.withResolvers<void>();
	const install = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'check_for_update') return '1.1.0';
		if (cmd === 'install_update') {
			install(args);
			return transfer.promise;
		}
	});
	await startup();
	const notice = await screen.findByRole('button', {
		name: 'Update available',
	});
	expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
	await user.click(notice);
	expect(screen.getByRole('dialog')).toHaveAccessibleName(
		'Update to Insight 1.1.0',
	);
	await user.click(screen.getByRole('button', { name: 'Later' }));
	expect(install).not.toHaveBeenCalled();
	await user.click(notice);
	await user.click(screen.getByRole('button', { name: 'Update and restart' }));
	expect(install).toHaveBeenCalledWith({ version: '1.1.0' });
	expect(screen.getByRole('status')).toHaveTextContent('Updating Insight');
	transfer.reject({ code: 'external_error', message: 'Invalid signature' });
	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Invalid signature',
	);
	expect(
		screen.getByRole('button', { name: 'Update and restart' }),
	).toBeEnabled();
});
