import type { OcrPreferences } from '#lib/types/ocr.js';

export const ocrEngineLabels: Record<OcrPreferences['engine'], string> = {
	automatic: 'Automatic',
	tesseract: 'Tesseract only',
	paddleocr: 'PaddleOCR only',
};

export const ocrTessdataLabels: Record<
	NonNullable<OcrPreferences['tessdata']> | 'default',
	string
> = {
	default: 'Default',
	fast: 'Fast',
	best: 'Best',
};

export const ocrPaddleModelLabels: Record<
	NonNullable<OcrPreferences['paddle_model']> | 'default',
	string
> = {
	default: 'Default',
	v5_mobile: 'PP-OCRv5 Mobile',
	v5_server: 'PP-OCRv5 Server',
	v6_tiny: 'PP-OCRv6 Tiny',
	v6_small: 'PP-OCRv6 Small',
	v6_medium: 'PP-OCRv6 Medium',
};

const packNames = new Map([
	['aze_cyrl', 'Azerbaijani (Cyrillic)'],
	['chi_sim', 'Chinese (Simplified)'],
	['chi_sim_vert', 'Chinese (Simplified, vertical)'],
	['chi_tra', 'Chinese (Traditional)'],
	['chi_tra_vert', 'Chinese (Traditional, vertical)'],
	['deu_latf', 'German (Fraktur)'],
	['equ', 'Math and equations'],
	['frk', 'German (Fraktur)'],
	['ita_old', 'Italian (Old)'],
	['jpn_vert', 'Japanese (vertical)'],
	['kat_old', 'Georgian (Old)'],
	['kor_vert', 'Korean (vertical)'],
	['osd', 'Orientation and script detection'],
	['spa_old', 'Spanish (Old)'],
	['srp_latn', 'Serbian (Latin)'],
	['uzb_cyrl', 'Uzbek (Cyrillic)'],
]);

const languageNames = new Intl.DisplayNames('en', {
	type: 'language',
	fallback: 'none',
});

/** Name an OCR language, keeping the pack ID visible for nonstandard codes. */
export function ocrLanguageLabel(id: string): string {
	const pack = packNames.get(id);
	if (pack) return `${pack} [${id}]`;
	return (/^[a-z]{3}$/.test(id) ? languageNames.of(id) : undefined) ?? id;
}
