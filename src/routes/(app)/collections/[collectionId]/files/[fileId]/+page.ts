import {
	getFile,
	getFileExtraction,
	getExtractionHistory,
} from '#lib/api/file.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { PageLoad } from './$types';

const readProblems = {
	file_not_found: 'This file is not available',
	artifact_not_found: 'This extraction is not retained',
	waiting_for_content: 'Waiting for content',
	not_extracted: 'This file has no readable extraction',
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

async function loadFileMetadata(collectionId: string, fileId: string) {
	try {
		return {
			file: await getFile(collectionId, fileId),
			problem: null,
		};
	} catch (error) {
		return { file: null, problem: readProblem(error) };
	}
}

async function loadExtractionHistory(collectionId: string, fileId: string) {
	try {
		return {
			entries: await getExtractionHistory(collectionId, fileId),
			error: null,
		};
	} catch (error) {
		return { entries: null, error: describeError(error) };
	}
}

async function readFile(
	collectionId: string,
	fileId: string,
	revisions: string[],
) {
	const revision = revisions[0] ?? null;
	if (
		revisions.length > 1 ||
		(revision !== null && (!revision || revision.trim() !== revision))
	) {
		const { file, problem } = await loadFileMetadata(collectionId, fileId);
		return file === null
			? { kind: 'problem' as const, file, revision: null, problem }
			: { kind: 'invalid' as const, file, revision: null };
	}

	try {
		const extraction = await getFileExtraction(
			collectionId,
			fileId,
			revision,
			[],
		);
		return {
			kind: 'read' as const,
			file: extraction.file,
			revision,
			extraction,
		};
	} catch (error) {
		const problem = readProblem(error);
		// Metadata can restore the header and actions, but cannot override the
		// exact read's error (a named extraction may sync before membership).
		const { file } = await loadFileMetadata(collectionId, fileId);
		return { kind: 'problem' as const, file, revision, problem };
	}
}

export const load: PageLoad = async ({ params, depends, url }) => {
	const { collectionId, fileId } = params;
	depends(dataKeys.collection(collectionId));
	const view = await readFile(
		collectionId,
		fileId,
		url.searchParams.getAll('rev'),
	);
	// The reader needn't wait for the other versions' metadata.
	const history =
		view.file?.membership.state === 'active'
			? loadExtractionHistory(collectionId, fileId)
			: null;
	return { view, history };
};
