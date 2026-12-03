import { getDocument, getDocumentExtraction } from '#lib/api/document.js';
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

type ReadProblem = { title: string; message: string };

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
		return {
			title: readProblems[error.code as keyof typeof readProblems],
			message: error.message,
		};
	}
	throw error;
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
		};
	}

	if (request.kind === 'invalid') {
		return { summary, request, extraction: null, problem: null };
	}

	try {
		const extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			request.revision,
			request.ranges,
		);
		return { summary, request, extraction, problem: null };
	} catch (error) {
		return { summary, request, extraction: null, problem: readProblem(error) };
	}
};
