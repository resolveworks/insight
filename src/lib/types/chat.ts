import type { FileSummary, SearchCoverage } from './files.js';

/** App-owned chat contract: what `insight` renders and what a run streams. */

export type TranscriptKind =
	'user_text' | 'assistant_text' | 'reasoning' | 'tool_call' | 'tool_result';

/** A document reference does not select a particular extraction. */
export interface DocumentReference {
	collection_id: string;
	file_id: string;
	file_name: string;
}

/**
 * Where a cited passage lives: the collection, file and evidence revision
 * its byte range was taken from. Offsets are half-open UTF-8 bytes into that
 * revision's evidence text, never string indices.
 */
export interface Citation extends DocumentReference {
	revision: string;
	start_byte: number;
	end_byte: number;
}

/** A passage a tool returned, for opening it from the conversation. */
export interface PassageRef {
	citation: Citation;
	/** The full text the agent saw, including context around a match. */
	segments: { text: string; highlight: boolean }[];
}

/** An image occurrence returned by a figure read. */
export interface FigureRef {
	collection_id: string;
	file_id: string;
	revision: string;
	occurrence: number;
}

export interface SearchPreview extends PassageRef {
	match_count: number;
	partially_indexed: boolean;
}

/** Recorded results, independent of the current catalog and source selection. */
export type ToolActivity =
	| {
			kind: 'search';
			total_hits: number;
			hits: SearchPreview[];
			coverage: SearchCoverage;
			more: boolean;
	  }
	| {
			kind: 'find';
			passages: PassageRef[];
			partially_indexed: boolean;
			coverage: SearchCoverage;
			more: boolean;
	  }
	| { kind: 'read'; passage: PassageRef }
	| { kind: 'figure'; figure: FigureRef; image_supplied: boolean }
	| {
			kind: 'browse';
			next_offset: number | null;
			total: number;
			files: FileSummary[];
			coverage: SearchCoverage;
	  };

/** A reference to exact evidence or to a whole document, cited in an answer. */
export type AnswerCitation = [
	marker: string,
	target:
		{ citation: Citation; text: string } | { citation: DocumentReference },
];

/** One renderable block of a conversation. */
export interface TranscriptItem {
	/** `"<message_index>-<block_index>"` over the conversation. */
	key: string;
	kind: TranscriptKind;
	/** Tool name for tool kinds, '' otherwise. */
	name: string;
	/** The body: text, reasoning, tool-call args, or a tool error. */
	text: string;
	/** Part of the in-flight run. */
	provisional: boolean;
	/** Tool result failed. */
	is_error: boolean;
	/** Answer or reasoning receiving deltas. */
	streaming: boolean;
	/** Structured result for a successful tool call. */
	activity: ToolActivity | null;
	/** Original markers and their resolved targets, in order of appearance. */
	answer_citations: AnswerCitation[];
}

export type ChatEvent =
	| { type: 'item_upserted'; item: TranscriptItem }
	| { type: 'items_removed'; keys: string[] }
	| { type: 'run_finished'; items: TranscriptItem[] }
	| { type: 'run_failed'; message: string };

export interface ConversationView {
	id: string;
	collection_id: string;
	title: string;
	transcript: TranscriptItem[];
}

export interface ConversationSummary {
	id: string;
	title: string;
}
