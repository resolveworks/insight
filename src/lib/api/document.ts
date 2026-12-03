import { invoke } from '@tauri-apps/api/core';
import { refreshCollection } from '#lib/invalidation.js';
import type {
	DocumentExtraction,
	DocumentPage,
	DocumentSummary,
	ImportCapabilities,
	ImportFailure,
	ImportReport,
	PipelineProgress,
	SourceRange,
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

/** Read the complete canonical Markdown from the current or named extraction. */
export async function getDocumentExtraction(
	collectionId: string,
	documentId: string,
	revision: string | null,
	ranges: SourceRange[],
): Promise<DocumentExtraction> {
	return invoke<DocumentExtraction>('get_document_extraction', {
		collectionId,
		documentId,
		revision,
		ranges,
	});
}

/** Load a retained figure's raw bytes from the named extraction. */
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
	revision: string | null,
): Promise<void> {
	await invoke('open_document_original', {
		collectionId,
		documentId,
		revision,
	});
}

/** Create another extraction of a document's stored original, then re-read. */
export async function createExtraction(
	collectionId: string,
	documentId: string,
): Promise<void> {
	await invoke('create_extraction', { collectionId, documentId });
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

/** Read the formats supported by the linked extractor. */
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

/** Read the failures retained for this collection's import period. */
export async function getImportFailures(
	collectionId: string,
	importId: number,
): Promise<ImportFailure[]> {
	return invoke<ImportFailure[]>('get_import_failures', {
		collectionId,
		importId,
	});
}

/** Read active pipeline work and retained import results. */
export async function getPipelineProgress(): Promise<PipelineProgress[]> {
	return invoke<PipelineProgress[]>('get_pipeline_progress');
}
