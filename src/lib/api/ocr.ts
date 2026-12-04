import { invalidate } from '$app/navigation';
import { invoke } from '@tauri-apps/api/core';
import { dataKeys } from '#lib/invalidation.js';
import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';

/** Read the app-global OCR preferences and available languages. */
export function getOcrSettings(): Promise<OcrSettings> {
	return invoke<OcrSettings>('get_ocr_settings');
}

/** Save the preferences, then re-read the settings page data. */
export async function setOcrPreferences(
	preferences: OcrPreferences,
): Promise<void> {
	await invoke('set_ocr_preferences', { preferences });
	await invalidate(dataKeys.ocr);
}
