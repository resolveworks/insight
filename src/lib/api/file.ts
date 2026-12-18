import { invoke } from '@tauri-apps/api/core';
import { refreshCollection } from '#lib/invalidation.js';
import type {
	FileBatchReport,
	FileExtraction,
	FileMetadata,
	FileWindow,
	ExtractionHistoryEntry,
	ImportCapabilities,
	ImportFailure,
	PipelineProgress,
	SourceRange,
} from '#lib/types/files.js';
import type { OcrPreferences } from '#lib/types/ocr.js';

/** Read a bounded list window starting at the anchor’s current rank or the numeric offset. */
export async function listFiles(
	collectionId: string,
	query: string,
	trashed = false,
	offset = 0,
	limit = 50,
	anchorFileId?: string | null,
): Promise<FileWindow> {
	return invoke<FileWindow>('get_files', {
		collectionId,
		query,
		trashed,
		offset,
		limit,
		...(anchorFileId !== undefined && { anchorFileId }),
	});
}

/** Read all matching file IDs, without fetching their rows. */
export function getMatchingFileIds(
	collectionId: string,
	query: string,
	trashed: boolean,
): Promise<string[]> {
	return invoke('get_matching_file_ids', {
		collectionId,
		query,
		trashed,
	});
}

/** Trash selected files, then re-read the collection and its listing. */
export async function trashFiles(
	collectionId: string,
	fileIds: string[],
): Promise<FileBatchReport> {
	const report = await invoke<FileBatchReport>('trash_files', {
		collectionId,
		fileIds,
	});
	await refreshCollection(collectionId);
	return report;
}

/** Restore selected files, then re-read the collection and its listing. */
export async function restoreFiles(
	collectionId: string,
	fileIds: string[],
): Promise<FileBatchReport> {
	const report = await invoke<FileBatchReport>('restore_files', {
		collectionId,
		fileIds,
	});
	await refreshCollection(collectionId);
	return report;
}

/** Re-extract, returning the new revision for a single successful file. */
export async function reextractFiles(
	collectionId: string,
	fileIds: string[],
	preferences: OcrPreferences,
): Promise<string | null> {
	const revision = await invoke<string | null>('reextract_files', {
		collectionId,
		fileIds,
		preferences,
	});
	await refreshCollection(collectionId);
	return revision;
}

/** Read one member's metadata without reading an extraction. */
export async function getFile(
	collectionId: string,
	fileId: string,
): Promise<FileMetadata> {
	return invoke<FileMetadata>('get_file', {
		collectionId,
		fileId,
	});
}

/** Read the complete canonical Markdown from the current or named extraction. */
export async function getFileExtraction(
	collectionId: string,
	fileId: string,
	revision: string | null,
	ranges: SourceRange[],
): Promise<FileExtraction> {
	return invoke<FileExtraction>('get_file_extraction', {
		collectionId,
		fileId,
		revision,
		ranges,
	});
}

/** Read a file's extraction history in backend order, newest first. */
export async function getExtractionHistory(
	collectionId: string,
	fileId: string,
): Promise<ExtractionHistoryEntry[]> {
	return invoke<ExtractionHistoryEntry[]>('get_extraction_history', {
		collectionId,
		fileId,
	});
}

/** Load a retained figure's raw bytes from the named extraction. */
export async function getFileFigure(
	collectionId: string,
	fileId: string,
	revision: string,
	occurrence: number,
): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('get_file_figure', {
		collectionId,
		fileId,
		revision,
		occurrence,
	});
}

/** Open a file's stored original in the OS default handler. */
export async function openFileOriginal(
	collectionId: string,
	fileId: string,
	revision: string | null,
): Promise<void> {
	await invoke('open_file_original', {
		collectionId,
		fileId,
		revision,
	});
}

/** Select an extraction for search and research, queue reindexing, then re-read. */
export async function selectExtraction(
	collectionId: string,
	fileId: string,
	revision: string,
): Promise<void> {
	await invoke('select_extraction', { collectionId, fileId, revision });
	await refreshCollection(collectionId);
}

/** Trash a file, then re-read the collection and its listing. */
export async function trashFile(
	collectionId: string,
	fileId: string,
): Promise<void> {
	await invoke('trash_file', { collectionId, fileId });
	await refreshCollection(collectionId);
}

/** Restore a trashed file, then re-read the collection and its listing. */
export async function restoreFile(
	collectionId: string,
	fileId: string,
): Promise<void> {
	await invoke('restore_file', { collectionId, fileId });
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
): Promise<void> {
	await invoke<void>('start_import', { paths, collectionId });
	await refreshCollection(collectionId);
}

/** Read the failures retained for this collection's latest import period. */
export async function getImportFailures(
	collectionId: string,
): Promise<ImportFailure[]> {
	return invoke<ImportFailure[]>('get_import_failures', { collectionId });
}

/** Read active pipeline work and retained extraction results. */
export async function getPipelineProgress(): Promise<PipelineProgress[]> {
	return invoke<PipelineProgress[]>('get_pipeline_progress');
}
