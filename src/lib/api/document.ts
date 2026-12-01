import { invoke } from '@tauri-apps/api/core';
import { refreshCollection } from '#lib/invalidation.js';
import type {
	Citation,
	DocumentOutline,
	DocumentPage,
	DocumentSummary,
	ImportCapabilities,
	ImportReport,
	Passage,
	PipelineProgress,
	SearchResponse,
} from '#lib/types/documents.js';

/** List one bounded page of a collection's documents. */
export async function listDocuments(
	collectionId: string,
	includeTrashed = false,
	offset = 0,
	limit = 50,
): Promise<DocumentPage> {
	return invoke<DocumentPage>('get_documents', {
		collectionId,
		includeTrashed,
		offset,
		limit,
	});
}

/** Read one document's summary. */
export async function getDocument(
	collectionId: string,
	documentId: string,
): Promise<DocumentSummary> {
	return invoke<DocumentSummary>('get_document', {
		collectionId,
		documentId,
	});
}

/** Read a document's reader projection: revision, units, locations and figures. */
export async function getDocumentOutline(
	collectionId: string,
	documentId: string,
): Promise<DocumentOutline> {
	return invoke<DocumentOutline>('get_document_outline', {
		collectionId,
		documentId,
	});
}

/**
 * Read a bounded window of a document's current evidence.
 *
 * `revision` is checked when the caller has one: a citation from older
 * evidence is rejected instead of being applied to another text.
 */
export async function readDocument(
	collectionId: string,
	documentId: string,
	revision: string | null,
	startByte: number,
	maxBytes: number,
): Promise<Passage> {
	return invoke<Passage>('read_document', {
		collectionId,
		documentId,
		revision,
		startByte,
		maxBytes,
	});
}

/** Open a citation: the cited bytes with bounded context around them. */
export async function resolveCitation(
	collectionId: string,
	citation: Citation,
	contextBytes: number,
): Promise<Passage> {
	return invoke<Passage>('resolve_citation', {
		collectionId,
		citation,
		contextBytes,
	});
}

/** Find every literal occurrence of `query` in a document's complete evidence. */
export async function findInDocument(
	collectionId: string,
	documentId: string,
	query: string,
	limit: number,
	contextBytes: number,
): Promise<Passage[]> {
	return invoke<Passage[]>('find_in_document', {
		collectionId,
		documentId,
		query,
		limit,
		contextBytes,
	});
}

/** Ranked search over one collection's active, ready documents. */
export async function searchDocuments(
	collectionId: string,
	query: string,
	limit: number,
): Promise<SearchResponse> {
	return invoke<SearchResponse>('search_documents', {
		collectionId,
		query,
		limit,
	});
}

/** Load a figure's raw bytes for the document's current revision. */
export async function getDocumentFigure(
	collectionId: string,
	documentId: string,
	revision: string,
	occurrence: number,
): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('get_document_figure', {
		collectionId,
		documentId,
		revision,
		occurrence,
	});
}

/** Open a document's stored original in the OS default handler. */
export async function openDocumentOriginal(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('open_document_original', { collectionId, documentId });
}

/** Re-extract a document whose extraction failed, then re-read the collection. */
export async function retryExtraction(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('retry_extraction', { collectionId, documentId });
	await refreshCollection(collectionId);
}

/** Extract a pending original whose importer is unavailable, then re-read. */
export async function processPending(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('process_pending', { collectionId, documentId });
	await refreshCollection(collectionId);
}

/** Trash a document, then re-read the collection and its listing. */
export async function trashDocument(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('trash_document', { collectionId, documentId });
	await refreshCollection(collectionId);
}

/** Restore a trashed document, then re-read the collection and its listing. */
export async function restoreDocument(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('restore_document', { collectionId, documentId });
	await refreshCollection(collectionId);
}

/** What this build can actually import. */
export async function getImportCapabilities(): Promise<ImportCapabilities> {
	return invoke<ImportCapabilities>('get_import_capabilities');
}

/** Import files into a collection, then re-read the collection and its listing. */
export async function startImport(
	collectionId: string,
	paths: string[],
): Promise<ImportReport> {
	const report = await invoke<ImportReport>('start_import', {
		paths,
		collectionId,
	});
	await refreshCollection(collectionId);
	return report;
}

/** Read progress for every collection with active pipeline work. */
export async function getPipelineProgress(): Promise<PipelineProgress[]> {
	return invoke<PipelineProgress[]>('get_pipeline_progress');
}
