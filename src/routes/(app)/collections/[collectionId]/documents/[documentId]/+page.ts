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

	let summary;
	try {
		summary = await getDocument(collectionId, documentId);
	} catch (error) {
		return {
			summary: null,
			view: {
				kind: 'problem' as const,
				revision: null,
				problem: readProblem(error),
			},
		};
	}

	const active = summary.membership?.state === 'active';
	if (active && requestedTab === 'extractions') {
		depends(dataKeys.ocr);
		const [history, ocr] = await Promise.all([
			loadExtractionHistory(collectionId, documentId),
			loadOcrSettings(),
		]);
		return { summary, view: { kind: 'extractions' as const, history, ocr } };
	}

	const revision = revisions[0] ?? null;
	if (
		revisions.length > 1 ||
		(revision !== null && (!revision || revision.trim() !== revision))
	) {
		return { summary, view: { kind: 'invalid' as const } };
	}

	// A named extraction can be read even when the member is in trash or not main.
	let extraction;
	try {
		extraction = await getDocumentExtraction(
			collectionId,
			documentId,
			revision,
			[],
		);
	} catch (error) {
		return {
			summary,
			view: { kind: 'problem' as const, revision, problem: readProblem(error) },
		};
	}
	const history = active
		? await loadExtractionHistory(collectionId, documentId)
		: null;
	const version =
		history?.entries?.find((entry) => entry.revision === extraction.revision) ??
		null;
	return {
		summary,
		view: { kind: 'read' as const, revision, extraction, version },
	};
};
