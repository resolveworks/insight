import type { SourceOrigin } from '#lib/navigation/source-origin.js';

declare global {
	namespace App {
		interface PageState {
			sourceOrigin?: SourceOrigin;
		}
	}
}

export {};
