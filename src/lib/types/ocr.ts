/** Requested OCR engine, ordered languages, and optional models. */
export type OcrPreferences = {
	engine: 'automatic' | 'tesseract' | 'paddleocr';
	languages: string[];
	tessdata: 'fast' | 'best' | null;
	paddle_model:
		'v5_mobile' | 'v5_server' | 'v6_tiny' | 'v6_small' | 'v6_medium' | null;
};

/** App-global preferences and the available language IDs for each engine. */
export type OcrSettings = {
	preferences: OcrPreferences;
	tesseract_languages: string[];
	paddle_languages: string[];
};
