import { invoke } from '@tauri-apps/api/core';
import { refreshCollection } from '#lib/invalidation.js';
import type {
	DocumentBatchAction,
	DocumentBatchPreview,
	DocumentBatchReport,
	DocumentExtraction,
	DocumentWindow,
	DocumentSummary,
	ExtractionHistoryEntry,
	ImportCapabilities,
	ImportFailure,
	ImportReport,
	PipelineProgress,
	SourceRange,
} from '#lib/types/documents.js';
import type { OcrPreferences } from '#lib/types/ocr.js';

/** Read a bounded list window starting at the anchor’s current rank or the numeric offset. */
export async function listDocuments(
	collectionId: string,
	query: string,
	includeTrashed = false,
	offset = 0,
	limit = 50,
	anchorDocumentId?: string | null,
): Promise<DocumentWindow> {
	return invoke<DocumentWindow>('get_documents', {
		collectionId,
		query,
		includeTrashed,
		offset,
		limit,
		...(anchorDocumentId !== undefined && { anchorDocumentId }),
	});
}

/** Read all matching document IDs, without fetching their rows. */
export function getMatchingDocumentIds(
	collectionId: string,
	query: string,
	includeTrashed: boolean,
): Promise<string[]> {
	return invoke('get_matching_document_ids', {
		collectionId,
		query,
		includeTrashed,
	});
}

/** Preview which of the selected IDs are currently eligible for an action. */
export function previewDocumentBatch(
	collectionId: string,
	documentIds: string[],
	action: DocumentBatchAction,
): Promise<DocumentBatchPreview> {
	return invoke('preview_document_batch', {
		collectionId,
		documentIds,
		action,
	});
}

/** Trash the eligible documents, then re-read the collection and its listing. */
export async function trashDocuments(
	collectionId: string,
	documentIds: string[],
): Promise<DocumentBatchReport> {
	const report = await invoke<DocumentBatchReport>('trash_documents', {
		collectionId,
		documentIds,
	});
	await refreshCollection(collectionId);
	return report;
}

/** Re-extract eligible documents with one OCR recipe, then re-read. */
export async function reextractDocuments(
	collectionId: string,
	documentIds: string[],
	preferences: OcrPreferences,
): Promise<DocumentBatchReport> {
	const report = await invoke<DocumentBatchReport>('reextract_documents', {
		collectionId,
		documentIds,
		preferences,
	});
	await refreshCollection(collectionId);
	return report;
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

/** Read a document's extraction history in backend order, newest first. */
export async function getExtractionHistory(
	collectionId: string,
	documentId: string,
): Promise<ExtractionHistoryEntry[]> {
	return invoke<ExtractionHistoryEntry[]>('get_extraction_history', {
		collectionId,
		documentId,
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

/** Save a noncurrent extraction using the requested OCR settings, then re-read. */
export async function createExtraction(
	collectionId: string,
	documentId: string,
	preferences: OcrPreferences,
): Promise<void> {
	await invoke('create_extraction', { collectionId, documentId, preferences });
	await refreshCollection(collectionId);
}

/** Select an extraction for search and research, queue reindexing, then re-read. */
export async function selectExtraction(
	collectionId: string,
	documentId: string,
	revision: string,
): Promise<void> {
	await invoke('select_extraction', { collectionId, documentId, revision });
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

/** Read the failures retained for this collection's latest import. */
export async function getImportFailures(
	collectionId: string,
): Promise<ImportFailure[]> {
	return invoke<ImportFailure[]>('get_import_failures', { collectionId });
}

/** Read active pipeline work and retained import results. */
export async function getPipelineProgress(): Promise<PipelineProgress[]> {
	return invoke<PipelineProgress[]>('get_pipeline_progress');
}
