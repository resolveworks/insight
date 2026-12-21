import { expect, it, vi } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import type { Channel } from '@tauri-apps/api/core';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import ProviderSelector from './ProviderSelector.svelte';
import type {
	ProviderChoice,
	ProviderStatus,
	SignInPrompt,
} from '#lib/api/provider.js';

const openai: ProviderChoice = {
	vendor: 'openai',
	signed_in: null,
	protocols: [
		{
			id: 'responses',
			default_url: 'https://api.example.com/v1',
			requires_key: true,
		},
		{
			id: 'chat',
			default_url: 'https://api.example.com/v1',
			requires_key: true,
		},
	],
	models: [
		{ id: 'gpt-test', name: 'GPT Test', protocol: 'responses' },
		{ id: 'gpt-mini', name: 'GPT Mini', protocol: 'responses' },
		{ id: 'gpt-chat', name: 'GPT Chat', protocol: 'chat' },
	],
};

const local: ProviderChoice = {
	vendor: 'ollama',
	signed_in: null,
	protocols: [
		{
			id: 'chat',
			default_url: 'http://localhost:11434',
			requires_key: false,
		},
	],
	models: [],
};

const gateway: ProviderChoice = {
	...local,
	vendor: 'gateway',
	protocols: [
		{
			id: 'chat',
			default_url: null,
			requires_key: true,
		},
	],
};

const status: ProviderStatus = {
	vendor: 'openai',
	model: 'gpt-test',
	protocol: null,
	has_api_key: true,
	base_url: null,
	error: null,
};

function renderSelector(
	provider: ProviderStatus | null = null,
	providers = [openai, local, gateway],
) {
	return render(ProviderSelector, {
		props: { provider, providers, providerError: null },
	});
}

const vendorSelect = () => screen.getByLabelText('Provider');
const save = () => screen.getByRole('button', { name: 'Save' });
const key = () => screen.getByLabelText('API key');
const endpoint = () => screen.getByLabelText('API endpoint');

it('starts without a selected vendor and offers registered vendors and custom models', async () => {
	const user = userEvent.setup();
	const write = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'model_protocol') return 'responses';
		if (cmd === 'configure_provider') write(args);
	});
	renderSelector();

	expect(vendorSelect()).toHaveDisplayValue('Choose a provider');
	expect(
		within(vendorSelect())
			.getAllByRole('option')
			.map((option) => option.textContent),
	).toEqual(['Choose a provider', 'openai', 'ollama', 'gateway']);
	expect(save()).toBeDisabled();
	await user.selectOptions(vendorSelect(), 'openai');
	const model = screen.getByLabelText('Model');
	expect(model).toHaveDisplayValue('GPT Test');
	expect(key()).toBeVisible();
	expect(key()).toBeRequired();
	expect(endpoint()).not.toBeVisible();
	await user.click(screen.getByText('Advanced settings'));
	expect(screen.getByLabelText('API protocol')).toHaveDisplayValue('Automatic');
	await user.selectOptions(model, 'Enter a model name…');
	await user.type(screen.getByLabelText('Model name'), ' my-deployment ');
	await user.type(key(), ' secret ');
	await user.click(save());

	await screen.findByText('Provider settings saved.');
	expect(write).toHaveBeenCalledWith({
		provider: {
			vendor: 'openai',
			model: 'my-deployment',
			protocol: null,
			base_url: null,
			api_key: 'secret',
		},
		keepApiKey: false,
	});
});

it('shows a direct model field and a custom endpoint when the catalog has no defaults', async () => {
	const user = userEvent.setup();
	renderSelector();
	await user.selectOptions(vendorSelect(), 'gateway');
	expect(screen.queryByLabelText('Model')).not.toBeInTheDocument();
	expect(screen.getByLabelText('Model name')).toBeVisible();
	expect(endpoint()).toBeRequired();
	expect(endpoint()).toBeVisible();
	expect(screen.queryByLabelText('API protocol')).not.toBeInTheDocument();
});

it('redacts a saved key and keeps it for a model edit at the same endpoint and protocol', async () => {
	const user = userEvent.setup();
	const write = Promise.withResolvers<void>();
	const configure = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'model_protocol') return 'responses';
		if (cmd === 'configure_provider') {
			configure(args);
			return write.promise;
		}
	});
	const { rerender } = renderSelector({
		...status,
		model: 'private-model',
		base_url: 'https://gateway.example.com',
	});
	vi.mocked(invalidate).mockImplementationOnce(async () => {
		await rerender({
			provider: {
				...status,
				model: 'canonical-model',
				base_url: 'https://gateway.example.com',
			},
		});
	});

	expect(vendorSelect()).toHaveDisplayValue('openai');
	expect(screen.getByLabelText('Model name')).toHaveValue('private-model');
	expect(key()).toHaveValue('');
	expect(key()).toHaveAccessibleDescription(/keep the saved key/);
	expect(endpoint()).toBeVisible();
	await user.type(endpoint(), '  ');
	await user.selectOptions(screen.getByLabelText('Model'), 'GPT Mini');
	await user.click(save());
	expect(configure).toHaveBeenCalledWith({
		provider: {
			vendor: 'openai',
			model: 'gpt-mini',
			protocol: null,
			base_url: 'https://gateway.example.com',
			api_key: null,
		},
		keepApiKey: true,
	});
	expect(invalidate).not.toHaveBeenCalled();
	write.resolve();
	await screen.findByText('Provider settings saved.');
	expect(invalidate).toHaveBeenCalledWith('app:provider', true);
	expect(screen.getByLabelText('Model name')).toHaveValue('canonical-model');
	expect(key()).toHaveAccessibleDescription(/keep the saved key/);
});

it.each([
	['replace', 'new-key'],
	['remove', null],
] as const)('can %s a saved optional key', async (action, apiKey) => {
	const user = userEvent.setup();
	const write = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'configure_provider') write(args);
	});
	renderSelector({
		...status,
		vendor: 'ollama',
		model: 'local-model',
	});
	expect(key()).toBeVisible();
	if (action === 'replace') await user.type(key(), 'new-key');
	else
		await user.click(screen.getByRole('button', { name: 'Remove saved key' }));
	await user.click(save());
	await screen.findByText('Provider settings saved.');
	expect(write).toHaveBeenCalledWith({
		provider: {
			vendor: 'ollama',
			model: 'local-model',
			protocol: null,
			base_url: null,
			api_key: apiKey,
		},
		keepApiKey: false,
	});
});

it('does not send an endpoint or key entered for another vendor', async () => {
	const user = userEvent.setup();
	const write = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'configure_provider') write(args);
	});
	renderSelector({ ...status, base_url: 'https://gateway.example.com' });
	await user.type(key(), 'replacement');
	await user.selectOptions(vendorSelect(), 'ollama');
	await user.type(screen.getByLabelText('Model name'), 'local-model');
	await user.click(save());
	await screen.findByText('Provider settings saved.');
	expect(write).toHaveBeenCalledWith({
		provider: {
			vendor: 'ollama',
			model: 'local-model',
			protocol: null,
			base_url: null,
			api_key: null,
		},
		keepApiKey: false,
	});
});

it.each(['endpoint', 'protocol override', 'model protocol'])(
	'clears entered and saved keys when changing the %s',
	async (change) => {
		const user = userEvent.setup();
		renderSelector({ ...status, base_url: 'https://gateway.example.com' });
		await user.type(key(), 'replacement');
		if (change === 'endpoint') await user.clear(endpoint());
		else if (change === 'protocol override')
			await user.selectOptions(screen.getByLabelText('API protocol'), 'chat');
		else await user.selectOptions(screen.getByLabelText('Model'), 'GPT Chat');

		expect(key()).toHaveValue('');
		expect(key()).toBeRequired();
		expect(
			screen.queryByRole('button', { name: 'Remove saved key' }),
		).not.toBeInTheDocument();
		expect(save()).toBeDisabled();
	},
);

it('uses the protocol Rig resolves for a custom model and ignores stale lookups', async () => {
	const user = userEvent.setup();
	const first = Promise.withResolvers<string>();
	mockIPC((cmd, args) => {
		if (cmd === 'model_protocol')
			return (args as { model: string }).model === 'x' ? first.promise : 'chat';
	});
	const choice = {
		...openai,
		protocols: [
			openai.protocols[0],
			{ ...openai.protocols[1], default_url: 'https://other.example' },
		],
	};
	renderSelector(status, [choice]);
	await user.click(screen.getByText('Advanced settings'));
	await user.selectOptions(
		screen.getByLabelText('Model'),
		'Enter a model name…',
	);
	const model = screen.getByLabelText('Model name');
	await user.type(model, 'x');
	expect(save()).toBeDisabled();
	await user.type(model, 'y');
	expect(endpoint()).toHaveAttribute('placeholder', 'https://other.example');
	expect(key()).toBeRequired();
	await user.type(key(), 'replacement');
	first.resolve('responses');
	await user.click(model);
	expect(key()).toHaveValue('replacement');
	expect(endpoint()).toHaveAttribute('placeholder', 'https://other.example');
	expect(save()).toBeEnabled();
});

it('blocks saving an unresolved model until a protocol is selected', async () => {
	const user = userEvent.setup();
	mockIPC((cmd) => {
		if (cmd === 'model_protocol') throw { message: 'Cannot resolve protocol' };
	});
	renderSelector({ ...status, model: 'private-model' });
	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Cannot resolve protocol',
	);
	expect(save()).toBeDisabled();
	await user.click(screen.getByText('Advanced settings'));
	await user.selectOptions(screen.getByLabelText('API protocol'), 'chat');
	expect(screen.queryByRole('alert')).not.toBeInTheDocument();
	expect(key()).toBeRequired();
	await user.type(key(), 'replacement');
	expect(save()).toBeEnabled();
});

it('shows save errors without discarding changes or refreshing', async () => {
	const user = userEvent.setup();
	mockIPC((cmd) => {
		if (cmd === 'configure_provider')
			throw { code: 'io', message: 'Disk is read-only' };
	});
	renderSelector(status);
	const model = screen.getByLabelText('Model');
	await user.selectOptions(model, 'GPT Mini');
	await user.click(save());
	expect(await screen.findByRole('alert')).toHaveTextContent(
		'Disk is read-only',
	);
	expect(model).toHaveDisplayValue('GPT Mini');
	expect(save()).toBeEnabled();
	expect(invalidate).not.toHaveBeenCalled();
});

it('shows an unusable configuration and allows disabling it', async () => {
	const user = userEvent.setup();
	const disable = vi.fn();
	mockIPC((cmd) => {
		if (cmd === 'disable_provider') disable();
	});
	const { rerender } = renderSelector({ ...status, error: 'Invalid endpoint' });
	vi.mocked(invalidate).mockImplementationOnce(async () => {
		await rerender({ provider: null });
	});
	expect(screen.getByRole('alert')).toHaveTextContent('Invalid endpoint');
	await user.click(screen.getByRole('button', { name: 'Disable' }));
	await screen.findByText('Provider disabled.');
	expect(disable).toHaveBeenCalledOnce();
	expect(invalidate).toHaveBeenCalledWith('app:provider', true);
	expect(vendorSelect()).toHaveDisplayValue('Choose a provider');
	expect(
		screen.queryByRole('button', { name: 'Disable' }),
	).not.toBeInTheDocument();
});

const copilot: ProviderChoice = {
	vendor: 'copilot',
	signed_in: false,
	protocols: [],
	models: [{ id: 'gpt-test', name: 'GPT Test', protocol: 'chat' }],
};
const chatgpt: ProviderChoice = {
	...copilot,
	vendor: 'chatgpt',
};

it('shows Copilot device sign-in, opens the browser on request, and re-reads sign-in and sign-out', async () => {
	const user = userEvent.setup();
	const signIn = Promise.withResolvers<void>();
	const url = 'https://github.com/login/device';
	const openBrowser = vi.fn();
	const signOut = vi.fn();
	mockIPC((cmd, args) => {
		if (cmd === 'sign_in_provider') {
			const { vendor, onPrompt } = args as {
				vendor: string;
				onPrompt: Channel<SignInPrompt>;
			};
			expect(vendor).toBe('copilot');
			onPrompt.onmessage({ url, code: 'ABCD-EFGH' });
			return signIn.promise;
		}
		if (cmd === 'plugin:opener|open_url') openBrowser(args);
		if (cmd === 'sign_out_provider') signOut(args);
	});
	const { rerender } = renderSelector(null, [copilot]);
	vi.mocked(invalidate)
		.mockImplementationOnce(async () => {
			await rerender({ providers: [{ ...copilot, signed_in: true }] });
		})
		.mockImplementationOnce(async () => {
			await rerender({ providers: [copilot] });
		});
	await user.selectOptions(vendorSelect(), 'copilot');
	await user.selectOptions(
		screen.getByLabelText('Model'),
		'Enter a model name…',
	);
	await user.type(screen.getByLabelText('Model name'), 'my-snapshot');
	expect(screen.queryByLabelText('API key')).not.toBeInTheDocument();
	expect(screen.queryByLabelText('API endpoint')).not.toBeInTheDocument();
	expect(save()).toBeDisabled();
	await user.click(
		screen.getByRole('button', { name: 'Sign in with copilot' }),
	);
	expect(await screen.findByText('ABCD-EFGH')).toBeVisible();
	expect(openBrowser).not.toHaveBeenCalled();
	await user.click(screen.getByRole('button', { name: 'Open browser' }));
	expect(openBrowser).toHaveBeenCalledWith({ url });
	signIn.resolve();
	await screen.findByText('Signed in to copilot');
	await waitFor(() => expect(save()).toBeEnabled());
	expect(screen.getByLabelText('Model name')).toHaveValue('my-snapshot');
	expect(invalidate).toHaveBeenCalledWith('app:provider', true);
	await user.click(screen.getByRole('button', { name: 'Sign out' }));
	await screen.findByRole('button', { name: 'Sign in with copilot' });
	expect(signOut).toHaveBeenCalledWith({ vendor: 'copilot' });
	expect(invalidate).toHaveBeenCalledTimes(2);
	expect(save()).toBeDisabled();
});

it.each(['Cancel sign-in', 'leaving settings'])(
	'cancels ChatGPT browser sign-in on %s',
	async (action) => {
		const user = userEvent.setup();
		const signIn = Promise.withResolvers<void>();
		const cancel = vi.fn(() => signIn.reject({ message: 'Sign-in cancelled' }));
		const openBrowser = vi.fn();
		mockIPC((cmd, args) => {
			if (cmd === 'sign_in_provider') {
				const { onPrompt } = args as { onPrompt: Channel<SignInPrompt> };
				onPrompt.onmessage({
					url: 'https://auth.example.com/authorize',
					code: null,
				});
				return signIn.promise;
			}
			if (cmd === 'cancel_provider_sign_in') cancel();
			if (cmd === 'plugin:opener|open_url') openBrowser(args);
		});
		const { unmount } = renderSelector(null, [chatgpt]);
		await user.selectOptions(vendorSelect(), 'chatgpt');
		await user.click(
			screen.getByRole('button', { name: 'Sign in with chatgpt' }),
		);
		expect(
			await screen.findByText(/Complete sign-in in your browser/),
		).toBeVisible();
		expect(openBrowser).not.toHaveBeenCalled();
		if (action === 'leaving settings') unmount();
		else {
			await user.click(screen.getByRole('button', { name: 'Cancel sign-in' }));
			expect(
				screen.getByRole('button', { name: 'Sign in with chatgpt' }),
			).toBeEnabled();
			expect(screen.queryByRole('alert')).not.toBeInTheDocument();
		}
		expect(cancel).toHaveBeenCalledOnce();
		expect(invalidate).not.toHaveBeenCalled();
	},
);
