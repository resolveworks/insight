import { invoke } from '@tauri-apps/api/core';
import type { LayoutLoad } from './$types';

// Don't wait for GitHub to open the workspace. Offline startup is normal.
export const load = (() => ({
	update: invoke<string | null>('check_for_update').catch(() => null),
})) satisfies LayoutLoad;
