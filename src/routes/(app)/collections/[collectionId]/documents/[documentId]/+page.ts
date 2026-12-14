import {
	getDocument,
	getDocumentExtraction,
	getExtractionHistory,
} from '#lib/api/document.js';
import { getOcrSettings } from '#lib/api/ocr.js';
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

async function loadOcrSettings() {
	try {
		return { settings: await getOcrSettings(), error: null };
	} catch (error) {
		return { settings: null, error: describeError(error) };
	}
}

export const load: PageLoad = async ({ params, depends, url }) => {
	const { collectionId, documentId } = params;
	depends(dataKeys.collection(collectionId));
	const requestedTab = url.searchParams.get('tab');
	const revisions = url.searchParams.getAll('rev');

	const revision = revisions[0] ?? null;
	const invalidRevision =
		revisions.length > 1 ||
		(revision !== null && (!revision || revision.trim() !== revision));

	let document;
	if (requestedTab === 'extractions' || invalidRevision) {
		const metadata = await loadDocumentMetadata(collectionId, documentId);
		if (metadata.document === null) {
			return {
				view: {
					kind: 'problem' as const,
					document: null,
					revision: null,
					problem: metadata.problem,
				},
			};
		}
		document = metadata.document;
		if (
			requestedTab === 'extractions' &&
			document.membership.state === 'active'
		) {
			depends(dataKeys.ocr);
			const [history, ocr] = await Promise.all([
				loadExtractionHistory(collectionId, documentId),
				loadOcrSettings(),
			]);
			return { view: { kind: 'extractions' as const, document, history, ocr } };
		}
		if (invalidRevision)
			return { view: { kind: 'invalid' as const, document } };
	}

	try {
		const extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			revision,
			[],
		);
		return { view: { kind: 'read' as const, revision, extraction } };
	} catch (error) {
		const problem = readProblem(error);
		// Metadata can restore the header and actions, but cannot override the
		// exact read's error (a named extraction may sync before membership).
		document ??= (await loadDocumentMetadata(collectionId, documentId))
			.document;
		return { view: { kind: 'problem' as const, document, revision, problem } };
	}
};
