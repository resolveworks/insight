import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
import {
	render,
	screen,
	waitFor,
	fireEvent,
	cleanup,
} from '@testing-library/svelte';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import ProviderSelector from './ProviderSelector.svelte';
import type { CurrentProvider, ProviderStatus } from '#lib/api/provider.js';

const SELECTIONS = ['ollama/openai', 'openai/openai'];

const MODELS: Record<string, Array<{ id: string; name: string }>> = {
	'openai/openai': [
		{ id: 'gpt-4o', name: 'GPT-4o' },
		{ id: 'gpt-4o-mini', name: 'GPT-4o mini' },
	],
	'ollama/openai': [{ id: 'llama3', name: 'Llama 3' }],
};

const idleStatus: ProviderStatus = { family: null, model: null, error: null };

function renderSelector(
	current: CurrentProvider | null,
	status: ProviderStatus = idleStatus,
	providerError: string | null = null,
) {
	render(ProviderSelector, {
		props: { provider: { current, status }, providerError },
	});
}

afterEach(() => {
	cleanup();
});

describe('ProviderSelector', () => {
	beforeEach(() => {
		vi.mocked(invalidate).mockClear();
	});

	it('offers rig selections and preselects the configured provider and model', async () => {
		mockIPC((cmd) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models') return MODELS['openai/openai'];
		});
		renderSelector(
			{
				family: 'openai/openai',
				model: 'gpt-4o',
				api_key: 'sk-stored',
				base_url: null,
			},
			{ family: 'openai/openai', model: 'gpt-4o', error: null },
		);

		const provider = (await screen.findByLabelText(
			'Provider',
		)) as HTMLSelectElement;
		await waitFor(() => expect(provider.value).toBe('openai/openai'));
		expect(Array.from(provider.options).map((o) => o.value)).toEqual(
			SELECTIONS,
		);

		const model = screen.getByLabelText('Model') as HTMLSelectElement;
		await waitFor(() => expect(model.value).toBe('gpt-4o'));
		expect(
			screen.getByRole('option', { name: 'GPT-4o mini' }),
		).toBeInTheDocument();

		expect((screen.getByLabelText('API Key') as HTMLInputElement).value).toBe(
			'sk-stored',
		);
		expect(screen.getByLabelText('Base URL')).toBeInTheDocument();
	});

	it('shows a failed provider read in the form', async () => {
		mockIPC((cmd) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models') return [];
		});
		render(ProviderSelector, {
			props: {
				provider: null,
				providerError: 'malformed settings file',
			},
		});

		expect(
			await screen.findByText('malformed settings file'),
		).toBeInTheDocument();
		expect(screen.getByLabelText('Provider')).toBeInTheDocument();
	});

	it('shows a failed selection listing instead of an empty select', async () => {
		const reason = 'provider catalog unavailable';
		mockIPC((cmd) => {
			if (cmd === 'list_providers')
				throw { code: 'external_error', message: reason };
		});
		renderSelector(null);

		expect(await screen.findByText(reason)).toBeInTheDocument();
	});

	it('shows a failed model listing instead of an empty model select', async () => {
		const reason = 'model catalog unavailable';
		mockIPC((cmd) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models')
				throw { code: 'external_error', message: reason };
		});
		renderSelector(null);

		expect(await screen.findByText(reason)).toBeInTheDocument();
	});

	it('says why a configured provider cannot be used', async () => {
		const reason = 'no registered provider is named `deepseek`';
		mockIPC((cmd) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models') return [];
		});
		renderSelector(
			{
				family: 'deepseek',
				model: 'deepseek-flash',
				api_key: 'sk',
				base_url: null,
			},
			{ family: 'deepseek', model: 'deepseek-flash', error: reason },
		);

		expect(await screen.findByText(reason)).toBeInTheDocument();
	});

	it('swaps the model list when the provider changes', async () => {
		mockIPC((cmd, args) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models')
				return MODELS[(args as { family: string }).family];
		});
		renderSelector(null);

		const provider = (await screen.findByLabelText(
			'Provider',
		)) as HTMLSelectElement;
		await waitFor(() => expect(provider.value).toBe('ollama/openai'));
		await waitFor(() =>
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'llama3',
			),
		);

		await fireEvent.change(provider, { target: { value: 'openai/openai' } });

		await waitFor(() =>
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'gpt-4o',
			),
		);
	});

	it('keeps a configured model the catalog does not list', async () => {
		mockIPC((cmd) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models') return MODELS['openai/openai'];
		});
		renderSelector(
			{
				family: 'openai/openai',
				model: 'my-private-deployment',
				api_key: 'sk',
				base_url: 'https://gateway.internal/v1',
			},
			{
				family: 'openai/openai',
				model: 'my-private-deployment',
				error: null,
			},
		);

		const model = (await screen.findByLabelText('Model')) as HTMLSelectElement;
		await waitFor(() => expect(model.value).toBe('my-private-deployment'));
		expect(
			screen.getByRole('option', { name: 'my-private-deployment' }),
		).toBeInTheDocument();
	});

	it('invokes configure_provider on save and refreshes the provider load', async () => {
		const saving = Promise.withResolvers<void>();
		const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			calls.push({ cmd, args: args as Record<string, unknown> });
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models')
				return MODELS[(args as { family: string }).family];
			if (cmd === 'configure_provider') return saving.promise;
		});
		renderSelector(null);

		const provider = (await screen.findByLabelText(
			'Provider',
		)) as HTMLSelectElement;
		await waitFor(() =>
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'llama3',
			),
		);
		await fireEvent.change(provider, { target: { value: 'openai/openai' } });
		await fireEvent.input(screen.getByLabelText('API Key'), {
			target: { value: ' sk-typed ' },
		});

		await waitFor(() => {
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'gpt-4o',
			);
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(screen.getByRole('button', { name: 'Saving…' })).toBeDisabled();
		expect(provider).toBeDisabled();
		saving.resolve();
		expect(await screen.findByText('Provider settings saved.')).toBeVisible();
		expect(provider).toBeEnabled();
		await fireEvent.input(screen.getByLabelText('Base URL'), {
			target: { value: 'https://example.com' },
		});
		expect(
			screen.queryByText('Provider settings saved.'),
		).not.toBeInTheDocument();

		await waitFor(() => {
			const call = calls.find((c) => c.cmd === 'configure_provider');
			expect(call?.args).toMatchObject({
				family: 'openai/openai',
				apiKey: 'sk-typed',
				baseUrl: null,
				model: 'gpt-4o',
			});
		});
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:provider', true),
		);
	});

	it('shows the message of a rejected configure, not the error object', async () => {
		const reason = "provider 'openai/openai' requires an API key";
		mockIPC((cmd, args) => {
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models')
				return MODELS[(args as { family: string }).family];
			if (cmd === 'configure_provider')
				throw { code: 'external_error', message: reason };
			return null;
		});
		renderSelector(null);

		const provider = (await screen.findByLabelText(
			'Provider',
		)) as HTMLSelectElement;
		await waitFor(() =>
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'llama3',
			),
		);
		await fireEvent.change(provider, { target: { value: 'openai/openai' } });
		await waitFor(() =>
			expect((screen.getByLabelText('Model') as HTMLSelectElement).value).toBe(
				'gpt-4o',
			),
		);

		screen.getByRole('button', { name: 'Save' }).click();

		expect(await screen.findByText(reason)).toBeInTheDocument();
		expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled();
		expect(screen.queryByText(/\[object Object\]/)).not.toBeInTheDocument();
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('disables the configured provider and refreshes the provider load', async () => {
		const disabling = Promise.withResolvers<void>();
		mockIPC((cmd) => {
			if (cmd === 'disable_provider') return disabling.promise;
			if (cmd === 'list_providers') return SELECTIONS;
			if (cmd === 'list_provider_models') return MODELS['openai/openai'];
			return null;
		});
		renderSelector(
			{
				family: 'openai/openai',
				model: 'gpt-4o',
				api_key: 'sk',
				base_url: null,
			},
			{ family: 'openai/openai', model: 'gpt-4o', error: null },
		);

		await fireEvent.click(screen.getByRole('button', { name: 'Disable' }));
		expect(screen.getByRole('button', { name: 'Disabling…' })).toBeDisabled();
		expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
		disabling.resolve();
		expect(await screen.findByText('Provider disabled.')).toBeVisible();
		await waitFor(() =>
			expect(invalidate).toHaveBeenCalledWith('app:provider', true),
		);
	});
});
