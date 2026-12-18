import { Channel, invoke } from '@tauri-apps/api/core';
import { refreshUpdates } from '#lib/invalidation.js';

export interface UpdateStatus {
	version: string;
	supported: boolean;
	automatic: boolean;
	available: { version: string; notes: string | null } | null;
}

export type UpdateProgress =
	{ phase: 'downloading'; percent: number | null } | { phase: 'installing' };

export function getUpdateStatus(): Promise<UpdateStatus> {
	return invoke('get_update_status');
}

export async function setAutomaticUpdateChecks(
	enabled: boolean,
): Promise<void> {
	await invoke('set_automatic_update_checks', { enabled });
	await refreshUpdates();
}

export async function checkForUpdate(): Promise<void> {
	await invoke('check_for_update');
	await refreshUpdates();
}

export function installUpdate(
	version: string,
	onProgress: (progress: UpdateProgress) => void,
): Promise<void> {
	return invoke('install_update', {
		version,
		onProgress: new Channel(onProgress),
	});
}
