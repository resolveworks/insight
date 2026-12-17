import {
	getDocument,
	getDocumentExtraction,
	getExtractionHistory,
} from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

const readProblems = {
	document_not_found: 'This document is not available',
	artifact_not_found: 'This extraction is not retained',
	waiting_for_content: 'Waiting for content',
	not_extracted: 'This document has no readable extraction',
};

/** Do not turn operational failures into claims about the extraction's availability. */
function readProblem(error: unknown) {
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

async function loadDocumentMetadata(collectionId: string, documentId: string) {
	try {
		return {
			document: await getDocument(collectionId, documentId),
			problem: null,
		};
	} catch (error) {
		return { document: null, problem: readProblem(error) };
	}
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

async function readDocument(
	collectionId: string,
	documentId: string,
	revisions: string[],
) {
	const revision = revisions[0] ?? null;
	if (
		revisions.length > 1 ||
		(revision !== null && (!revision || revision.trim() !== revision))
	) {
		const { document, problem } = await loadDocumentMetadata(
			collectionId,
			documentId,
		);
		return document === null
			? { kind: 'problem' as const, document, revision: null, problem }
			: { kind: 'invalid' as const, document, revision: null };
	}

	try {
		const extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			revision,
			[],
		);
		return {
			kind: 'read' as const,
			document: extraction.document,
			revision,
			extraction,
		};
	} catch (error) {
		const problem = readProblem(error);
		// Metadata can restore the header and actions, but cannot override the
		// exact read's error (a named extraction may sync before membership).
		const { document } = await loadDocumentMetadata(collectionId, documentId);
		return { kind: 'problem' as const, document, revision, problem };
	}
}

export const load: PageLoad = async ({ params, depends, url }) => {
	const { collectionId, documentId } = params;
	depends(dataKeys.collection(collectionId));
	const view = await readDocument(
		collectionId,
		documentId,
		url.searchParams.getAll('rev'),
	);
	// The reader needn't wait for the other versions' metadata.
	const history =
		view.document?.membership.state === 'active'
			? loadExtractionHistory(collectionId, documentId)
			: null;
	return { view, history };
};
