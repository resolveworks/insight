import { Channel, invoke } from '@tauri-apps/api/core';
import { refreshProvider } from '#lib/invalidation.js';

/** The active model configuration supplied by the root load, without secrets. */
export interface ProviderStatus {
	vendor: string;
	name: string;
	model: string;
	protocol: string | null;
	has_api_key: boolean;
	base_url: string | null;
	destination: string | null;
	error: string | null;
}

export interface ProviderProtocol {
	id: string;
	name: string;
	default_url: string | null;
	requires_key: boolean;
}

/** One vendor from the provider catalog. The first protocol is its default. */
export interface ProviderChoice {
	vendor: string;
	name: string;
	sign_in: boolean;
	signed_in: boolean;
	protocols: ProviderProtocol[];
	models: { id: string; name: string; protocol: string }[];
}

export interface SignInPrompt {
	url: string;
	code: string | null;
}

/** Read the choices and sign-in state for the settings page. */
export function listProviders(): Promise<ProviderChoice[]> {
	return invoke('list_providers');
}

/** Save the model configuration, then re-read it. */
export async function configureProvider(opts: {
	vendor: string;
	model: string;
	protocol: string | null;
	baseUrl: string | null;
	apiKey: string | null;
	keepApiKey: boolean;
}): Promise<void> {
	await invoke('configure_provider', opts);
	await refreshProvider();
}

/** Disable the configured model, then re-read the configuration. */
export async function disableProvider(): Promise<void> {
	await invoke('disable_provider');
	await refreshProvider();
}

/** Start sign-in, receiving browser or device prompts while it runs. */
export async function signInProvider(
	vendor: string,
	onPrompt: (prompt: SignInPrompt) => void,
): Promise<void> {
	await invoke('sign_in_provider', { vendor, onPrompt: new Channel(onPrompt) });
	await refreshProvider();
}

/** Cancel the in-progress sign-in. */
export function cancelProviderSignIn(): Promise<void> {
	return invoke('cancel_provider_sign_in');
}

/** Sign out of the selected vendor, then re-read its sign-in state. */
export async function signOutProvider(vendor: string): Promise<void> {
	await invoke('sign_out_provider', { vendor });
	await refreshProvider();
}

/** Open the provider's sign-in page in the system browser via Tauri opener. */
export function openSignInUrl(url: string): Promise<void> {
	return invoke('plugin:opener|open_url', { url });
}

/** Whether chat is enabled: a provider is configured and usable. */
export function isProviderReady(provider: ProviderStatus | null): boolean {
	return provider !== null && provider.error === null;
}

/**
 * The message of an error thrown by a command.
 *
 * Command errors arrive as `{ code, message }` objects rather than `Error`
 * instances.
 */
export function describeError(error: unknown): string {
	if (error instanceof Error) return error.message;
	if (typeof error === 'object' && error !== null && 'message' in error) {
		return String((error as { message: unknown }).message);
	}
	return String(error);
}
