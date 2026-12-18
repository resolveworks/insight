/** Requested OCR engine, languages, models, and page orientation detection. */
export type OcrPreferences = {
	engine: 'automatic' | 'tesseract' | 'paddleocr';
	languages: string[];
	tessdata: 'fast' | 'best' | null;
	paddle_model:
		'v5_mobile' | 'v5_server' | 'v6_tiny' | 'v6_small' | 'v6_medium' | null;
	detect_page_orientation: boolean;
};

/** App-global preferences and the available language IDs for each engine. */
export type OcrSettings = {
	preferences: OcrPreferences;
	tesseract_languages: string[];
	paddle_languages: string[];
};
