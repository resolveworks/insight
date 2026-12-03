import type { SourceRange } from './documents.js';

/** App-owned chat contract: what `insight` renders and what a run streams. */

export type TranscriptKind =
	'user_text' | 'assistant_text' | 'reasoning' | 'tool_call' | 'tool_result';

/**
 * Where a cited passage lives: the collection, document and evidence revision
 * its byte range was taken from. Offsets are half-open UTF-8 bytes into that
 * revision's evidence text, never string indices.
 */
export interface Citation {
	collection_id: string;
	document_id: string;
	document_name: string;
	revision: string;
	start_byte: number;
	end_byte: number;
}

/** A passage a tool returned, for opening it from the conversation. */
export interface PassageRef {
	citation: Citation;
	/** The exact quoted text, when the tool quoted one. */
	quote?: string;
}

/** An image occurrence returned by a bounded figure read. */
export interface FigureRef {
	collection_id: string;
	document_id: string;
	revision: string;
	occurrence: number;
}

export type EvidenceRef = PassageRef | { figure: FigureRef };

/** The quotation and immutable highlights chosen from a bounded tool passage. */
export interface AnswerCitation {
	quote: string;
	verified: boolean;
	citation: Citation;
	ranges: SourceRange[];
}

/** One renderable block of a conversation. */
export interface TranscriptItem {
	/** `"<message_index>-<block_index>"` over the conversation. */
	key: string;
	kind: TranscriptKind;
	/** Tool name for tool kinds, '' otherwise. */
	name: string;
	/** The body: text, reasoning, tool-call args, or tool result. */
	text: string;
	/** Part of the in-flight run. */
	provisional: boolean;
	/** Tool result failed. */
	is_error: boolean;
	/** Assistant text receiving deltas. */
	streaming: boolean;
	/** Evidence this block's tool returned; empty except on cited results. */
	evidence: EvidenceRef[];
	/** Indexed by app-owned citation markers in assistant text. */
	answer_citations: AnswerCitation[];
}

export type ChatEvent =
	| { type: 'item_upserted'; item: TranscriptItem }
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
