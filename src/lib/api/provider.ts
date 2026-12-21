import { Channel, invoke } from '@tauri-apps/api/core';
import { refreshProvider } from '#lib/invalidation.js';

/** The provider configuration stored in the settings file. */
export interface ProviderSettings {
	vendor: string;
	model: string;
	protocol: string | null;
	base_url: string | null;
	api_key: string | null;
}

/** The active model configuration supplied by the root load, without secrets. */
export interface ProviderStatus extends Omit<ProviderSettings, 'api_key'> {
	has_api_key: boolean;
	error: string | null;
}

export interface ProviderProtocol {
	id: string;
	default_url: string | null;
	requires_key: boolean;
}

/** One vendor from the provider catalog. The first protocol is its default. */
export interface ProviderChoice {
	vendor: string;
	/** null for providers without account sign-in. */
	signed_in: boolean | null;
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

/** Resolve an unlisted name through the same catalog as Research. */
export function modelProtocol(vendor: string, model: string): Promise<string> {
	return invoke('model_protocol', { vendor, model });
}

/** Save the model configuration, then re-read it. */
export async function configureProvider(
	provider: ProviderSettings,
	keepApiKey: boolean,
): Promise<void> {
	await invoke('configure_provider', { provider, keepApiKey });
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
