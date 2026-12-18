/** App-owned document contracts, mirroring the Tauri boundary. */
import type { OcrPreferences } from '#lib/types/ocr.js';

/** A collection as returned by the command layer. */
export interface Collection {
	id: string;
	/** `null` until the collection's metadata has synced from a peer. */
	name: string | null;
	/** Visible members, including known entries whose membership has not arrived. */
	document_count: number;
	created_at?: string;
}

/** A non-fatal warning raised while extracting. */
export interface Warning {
	source: string;
	message: string;
}

/** One page whose OCR failed while the rest of the document was extracted. */
export interface OcrFailure {
	/** The extractor's 1-based page number, for diagnostic context only. */
	page: number;
	error: string;
	/** Whether the page's content was retained or recovered another way. */
	recovered: boolean;
}

/** How the extracted text was produced. */
export type Method = 'native' | 'ocr' | 'mixed';

/** What the extractor reported about the evidence it produced. */
export interface Diagnostics {
	method?: Method;
	warnings?: Warning[];
	ocr_failures?: OcrFailure[];
}

/** Whether a document is an active member, as the collection records it. */
export type MembershipView =
	{ state: 'active' } | { state: 'trashed'; by: string; at: string };

/**
 * What a reader can honestly say about a document's content right now.
 *
 * A document is never shown with a false blank name or a fabricated state:
 * `waiting_for_content` means a record has not arrived, not that the file is
 * empty or broken.
 */
export type DocumentStatus =
	| { status: 'waiting_for_content' }
	| { status: 'waiting_for_evidence' }
	| { status: 'ready'; mime: string };

/** One document as a listing reports it. */
export interface DocumentSummary {
	/** The document's original hash. */
	id: string;
	/** `null` while the membership record's content is still arriving. */
	name: string | null;
	/** `null` while the membership record's content is still arriving. */
	membership: MembershipView | null;
	imported_by: string | null;
	imported_at: string | null;
	status: DocumentStatus;
	/** `null` while the document has no index record. */
	partially_indexed: boolean | null;
}

/** The collection's metadata for a known member. */
export interface DocumentMetadata {
	name: string;
	imported_by: string;
	imported_at: string;
	membership: MembershipView;
}

/** One bounded, contiguous window in a collection's filename listing. */
export interface DocumentWindow {
	/** The zero-based rank of the first row in this window. */
	offset: number;
	/** All documents matching the listing's filter. */
	total: number;
	documents: DocumentSummary[];
	/** The opaque version of the catalog snapshot this window came from. */
	version: string;
}

/** Final outcome for the selected IDs. */
export interface DocumentBatchReport {
	completed: number;
	skipped: number;
	failed: number;
}

/** A half-open range of UTF-8 bytes in the stored canonical Markdown. */
export interface SourceRange {
	start_byte: number;
	end_byte: number;
}

/** A figure of one extraction, addressed by occurrence. */
export interface FigureHandle {
	/** Zero-based index in this revision's figures. */
	occurrence: number;
	/** Exact Markdown image destination, never a URL to fetch. */
	href: string;
	mime: string;
}

/** A retained extraction and the collection's metadata for its document. */
export interface DocumentExtraction {
	document_id: string;
	document: DocumentMetadata;
	revision: string;
	current_revision: string | null;
	/** When this exact extraction was created. */
	created_at: string;
	markdown: string;
	figures: FigureHandle[];
	diagnostics: Diagnostics;
}

/** One retained revision and the OCR settings requested when it was created. */
export interface ExtractionHistoryEntry {
	revision: string;
	current: boolean;
	available: boolean;
	created_at: string | null;
	ocr: OcrPreferences | null;
}

/** Progress for one period of overlapping requests of the same kind. */
export interface ExtractionProgress {
	id: number;
	total: number;
	done: number;
	active: boolean;
	failed: number;
	skipped: number;
	first_error: string | null;
	reading: { name: string; pages_read: number } | null;
}

/** How current the local filename listing or extracted text search is. */
export type SearchState = 'ready' | 'checking' | 'updating' | 'incomplete';

/** Search coverage for this collection on this device. */
export interface SearchCoverage {
	catalog: SearchState;
	evidence: SearchState;
	/** Known documents without a filename yet. */
	unnamed: number;
	/** Active documents with filenames but without their selected evidence. */
	waiting: number;
	/** Active documents whose text is only partly searchable. */
	partial: number;
}

/** Current pipeline activity and the latest results for each kind of extraction. */
export interface PipelineProgress {
	collection_id: string;
	revision: number;
	/** Latest committed index change, or zero before any commits. */
	listing_revision: number;
	active: boolean;
	import: ExtractionProgress | null;
	reextraction: ExtractionProgress | null;
	search: SearchCoverage;
}

/** The import formats supported by this build. */
export interface ImportCapabilities {
	/** File extensions, without the dot, that this build's extractor handles. */
	extensions: string[];
}

/** A file that could not be imported. */
export interface ImportFailure {
	path: string;
	message: string;
}
