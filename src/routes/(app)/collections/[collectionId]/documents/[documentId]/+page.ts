import { getDocument, getDocumentText } from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';
import { dataKeys } from '#lib/invalidation.js';
import type { DocumentText } from '#lib/types/documents.js';
import type { PageLoad } from './$types';

/**
 * Read the document's extraction. A recently imported document may not have
 * one yet; that is an expected state, not a failed load. The collection
 * dependency re-runs this load when the pipeline finishes.
 */
async function readContent(
	collectionId: string,
	documentId: string,
): Promise<{ content: DocumentText | null; contentError: string | null }> {
	try {
		return {
			content: await getDocumentText(collectionId, documentId),
			contentError: null,
		};
	} catch (e) {
		if (!isTextNotFound(e)) throw e;
		return { content: null, contentError: describeError(e) };
	}
}

function isTextNotFound(error: unknown): boolean {
	return (
		typeof error === 'object' &&
		error !== null &&
		'code' in error &&
		(error as { code: unknown }).code === 'text_not_found'
	);
}

export const load: PageLoad = async ({ params, depends }) => {
	depends(dataKeys.collection(params.collectionId));

	const [document, extraction] = await Promise.all([
		getDocument(params.collectionId, params.documentId),
		readContent(params.collectionId, params.documentId),
	]);

	return { document, ...extraction };
};
