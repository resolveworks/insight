import type { ClientInit } from '@sveltejs/kit/hooks';
import { describeError } from '#lib/api/provider.js';
import { registerListeners } from '#lib/invalidation.js';

export let listenerError: string | null = null;

export const init: ClientInit = async () => {
	try {
		await registerListeners();
	} catch (error) {
		// A rejected init prevents Kit from mounting even the error screen.
		listenerError = describeError(error);
	}
};
