import {
	getDocument,
	getDocumentExtraction,
	getExtractionHistory,
} from '#lib/api/document.js';
import { getOcrSettings } from '#lib/api/ocr.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import { parseReaderRequest } from './reader-request.js';
import type { PageLoad } from './$types';

const readProblems = {
	document_not_found: 'This document is not available',
	artifact_not_found: 'This extraction is not retained',
	invalid_range: 'This citation is not a valid range of the extraction',
	waiting_for_content: 'Waiting for content',
	not_extracted: 'This document has no readable extraction',
};

type ReadProblem = {
	code: keyof typeof readProblems;
	title: string;
	message: string;
};

/** Do not turn operational failures into claims about the source's availability. */
function readProblem(error: unknown): ReadProblem {
	if (
		typeof error === 'object' &&
		error !== null &&
		'code' in error &&
		typeof error.code === 'string' &&
		Object.hasOwn(readProblems, error.code) &&
		'message' in error &&
		typeof error.message === 'string'
	) {
		const code = error.code as keyof typeof readProblems;
		return { code, title: readProblems[code], message: error.message };
	}
	throw error;
}

async function loadExtractionHistory(collectionId: string, documentId: string) {
	try {
		return {
			entries: await getExtractionHistory(collectionId, documentId),
			error: null,
		};
	} catch (error) {
		return { entries: null, error: describeError(error) };
	}
}

async function loadOcrSettings() {
	try {
		return { settings: await getOcrSettings(), error: null };
	} catch (error) {
		return { settings: null, error: describeError(error) };
	}
}

/** A named extraction is read even when the member is in trash or not current. */
export const load: PageLoad = async ({ params, depends, url }) => {
	const { collectionId, documentId } = params;
	depends(dataKeys.collection(collectionId));
	const request = parseReaderRequest(url.searchParams);

	let summary;
	try {
		summary = await getDocument(collectionId, documentId);
	} catch (error) {
		return {
			summary: null,
			request,
			extraction: null,
			problem: readProblem(error),
			extractionActions: null,
		};
	}

	if (request.kind === 'invalid') {
		return {
			summary,
			request,
			extraction: null,
			problem: null,
			extractionActions: null,
		};
	}

	let extraction = null;
	let problem = null;
	try {
		extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			request.revision,
			request.ranges,
		);
	} catch (error) {
		problem = readProblem(error);
	}

	let extractionActions = null;
	if (
		summary.membership?.state === 'active' &&
		problem?.code !== 'invalid_range' &&
		problem?.code !== 'document_not_found'
	) {
		depends(dataKeys.ocr);
		const [history, ocr] = await Promise.all([
			loadExtractionHistory(collectionId, documentId),
			loadOcrSettings(),
		]);
		extractionActions = { history, ocr };
	}
	return { summary, request, extraction, problem, extractionActions };
};
