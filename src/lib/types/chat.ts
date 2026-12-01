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
export interface EvidenceRef {
	citation: Citation;
	/** The exact quoted text, when the tool quoted one. */
	quote?: string;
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
	/** Tool call whose result has not arrived. */
	executing: boolean;
	/** Assistant text receiving deltas. */
	streaming: boolean;
	/** Passages this block's tool returned; empty except on cited results. */
	evidence: EvidenceRef[];
}

export type ChatEvent =
	| { type: 'item_upserted'; item: TranscriptItem }
	| { type: 'item_removed'; key: string }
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
