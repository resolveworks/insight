/**
 * App-owned document contracts, mirroring the Tauri boundary.
 *
 * Every shape here is a summary or a display projection: a listing never
 * carries evidence text or image bytes, and a passage carries the exact
 * revision and UTF-8 byte range its text was sliced from. Offsets are bytes,
 * never string indices.
 */
import type { Citation } from './chat.js';

export type { Citation };

/** A collection as returned by the command layer. */
export interface Collection {
	id: string;
	/** `null` until the collection's metadata has synced from a peer. */
	name: string | null;
	/** Visible members, including known entries whose membership has not arrived. */
	document_count: number;
	/** Total units across visible documents that report them. */
	total_units: number | null;
	created_at?: string;
}

/** What kind of unit a paginated document is divided into. */
export type UnitKind = 'page' | 'slide' | 'sheet';

/** The units a document is divided into, as the extractor reports them. */
export interface UnitSet {
	kind: UnitKind;
	/** How many units the document has, whether or not each kept text. */
	total: number;
}

/** One unit's text, as a half-open UTF-8 byte range of the extracted text. */
export interface Location {
	/** 1-based unit number. */
	number: number;
	/** Start byte of the unit's text (inclusive). */
	start: number;
	/** End byte of the unit's text (exclusive). */
	end: number;
	/** The sheet's display name, when the extractor supplied one. */
	sheet: string | null;
}

/** A non-fatal warning raised while extracting. */
export interface Warning {
	source: string;
	message: string;
}

/** One unit whose OCR failed while the rest of the document was extracted. */
export interface OcrFailure {
	/** 1-based unit number. */
	unit: number;
	error: string;
	/** Whether the unit's content was retained or recovered another way. */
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

/** Why an input could not be extracted. */
export type FailureKind = 'too_large' | 'unsupported' | 'corrupt' | 'extractor';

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
	| { status: 'pending' }
	| { status: 'waiting_for_evidence' }
	| { status: 'ready'; mime: string; units?: UnitSet }
	| { status: 'failed'; kind: FailureKind; message: string };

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

/** One page of a collection's document listing. */
export interface DocumentPage {
	/** Documents matching the listing's filter, before pagination. */
	total: number;
	/** The requested page. */
	documents: DocumentSummary[];
}

/** A run of displayed text, marked when it is the cited part of a passage. */
export interface TextSegment {
	text: string;
	highlight: boolean;
}

/** One unit whose extractor-reported range overlaps a passage. */
export interface UnitLabel {
	/** The 1-based page, slide or sheet number. */
	number: number;
	/** The sheet's display name, when the extractor supplied one. */
	sheet?: string;
}

/** A figure of the current revision, addressed by occurrence. */
export interface FigureHandle {
	/** The figure's occurrence index within the document's evidence. */
	occurrence: number;
	mime: string;
	/** The 1-based unit it appears on; missing for a document-level figure. */
	unit?: number;
}

/** A bounded passage of one document, with everything needed to show it. */
export interface Passage {
	/** Where exactly this passage came from. */
	citation: Citation;
	/** The passage's text, split at the cited range. */
	segments: TextSegment[];
	/** What the document's units are, when it is paginated. */
	unit_kind?: UnitKind;
	/** The units that cover the passage, in unit order. */
	labels: UnitLabel[];
	/** Total evidence text length in bytes. */
	total_bytes: number;
	has_more_before: boolean;
	has_more_after: boolean;
	/** Figures on the units the passage covers, and document-level figures. */
	figures: FigureHandle[];
}

/** A document's reader projection: everything except its text. */
export interface DocumentOutline {
	document_id: string;
	name: string;
	/** The revision citations must name. */
	revision: string;
	/** The MIME type the extractor detected for the original. */
	mime: string;
	units?: UnitSet;
	/** The units that kept a text range. */
	locations: Location[];
	/** Figures in document order, one per occurrence. */
	figures: FigureHandle[];
	/** How the text was produced and what could not be read. */
	diagnostics: Diagnostics;
	/** Total evidence text length in bytes. */
	text_bytes: number;
	/** Whether search coverage is partial for this document. */
	partially_indexed: boolean | null;
}

/** One ranked search hit. */
export interface SearchHit {
	document_id: string;
	document_name: string;
	/** The evidence revision the offsets belong to. */
	revision: string;
	score: number;
	partially_indexed: boolean;
	/** The passage the hit points at, or the start of the document. */
	passage: Passage;
	/** The exact matched text, when the body matched. */
	quote?: Citation;
}

/** A ranked search over one collection. */
export interface SearchResponse {
	total_hits: number;
	hits: SearchHit[];
}

/** Per-stage progress counts. */
export interface StageProgress {
	pending: number;
	active: number;
	completed: number;
	failed: number;
}

/** Pipeline progress for a collection across all stages. */
export interface PipelineProgress {
	collection_id: string;
	store: StageProgress;
	extract: StageProgress;
	index: StageProgress;
}

/** What this build can actually import. */
export interface ImportCapabilities {
	/** File extensions, without the dot, that this build's extractor handles. */
	extensions: string[];
	/** Largest original, in bytes, this build accepts. */
	max_original_bytes: number;
}

/** A file an import accepted, with the member it produced. */
export interface AcceptedImport {
	path: string;
	/** The document's original hash, which is its id. */
	document_id: string;
	/** Whether these bytes were already a member; nothing was renamed or restored. */
	duplicate: boolean;
	/** The member's name, as the collection records it. */
	name: string | null;
	/** The member as a listing reports it. */
	summary: DocumentSummary;
}

/** A file an import could not accept. */
export interface FailedImport {
	path: string;
	message: string;
}

/** The outcome of an import, file by file. */
export interface ImportReport {
	accepted: AcceptedImport[];
	failed: FailedImport[];
}
