import { fileCountLabel } from '#lib/api/collection.js';
import type {
	Citation,
	PassageRef,
	ToolActivity,
	TranscriptItem,
} from '#lib/types/chat.js';

/** A read row can represent several calls, without merging their evidence. */
type Outcome =
	| Exclude<ToolActivity, { kind: 'read' }>
	| { kind: 'read'; passages: PassageRef[] }
	| { kind: 'pending' }
	| { kind: 'failed'; message: string };

interface ToolStep {
	kind: 'tool';
	key: string;
	label: string;
	hint?: string;
	outcome: Outcome;
	/** Files or occurrences skipped by this page request. */
	offset: number;
}

export type ActivityStep =
	| ToolStep
	| { kind: 'reasoning'; key: string; text: string; streaming: boolean };

export type TranscriptBlock =
	| { kind: 'item'; key: string; item: TranscriptItem; citationOffset: number }
	| { kind: 'activity'; key: string; steps: ActivityStep[] };

export interface TranscriptTurn {
	key: string;
	blocks: TranscriptBlock[];
}

// A turn can contain several calls before their results. Pair same-name calls
// FIFO, then render in call order, not result order.
function pairResults(items: readonly TranscriptItem[]) {
	const pending = new Map<string, string[]>();
	const results = new Map<string, TranscriptItem>();
	for (const item of items) {
		if (item.kind === 'tool_call') {
			const queue = pending.get(item.name) ?? [];
			queue.push(item.key);
			pending.set(item.name, queue);
		} else if (item.kind === 'tool_result') {
			const key = pending.get(item.name)?.shift();
			if (key === undefined)
				throw new Error(`Tool result "${item.name}" has no matching tool call`);
			results.set(key, item);
		}
	}
	return results;
}

interface Arguments {
	query?: string;
	filename?: string;
	document?: string;
	offset?: number;
}

function callArguments(text: string): Arguments {
	// Arguments arrive in fragments. Never echo partial JSON into the row.
	try {
		return JSON.parse(text) ?? {};
	} catch {
		return {};
	}
}

function fileCount(returned: number, total: number) {
	if (total === 0) return 'No results';
	return returned === total
		? fileCountLabel(total)
		: `${returned} of ${fileCountLabel(total)}`;
}

function figureLabel(occurrence: number, filename?: string) {
	return `image ${occurrence + 1}${filename ? ` in ${filename}` : ''}`;
}

function toolStep(
	call: TranscriptItem,
	result: TranscriptItem | undefined,
	names: Map<string, string>,
	historyNames?: ReadonlyMap<string, string>,
): ToolStep {
	const args = callArguments(call.text);
	const base = {
		kind: 'tool' as const,
		key: call.key,
		offset: args.offset ?? 0,
	};
	const query = typeof args.query === 'string' ? ` “${args.query}”` : '';
	const fileName = (id: string) => names.get(id) ?? historyNames?.get(id);
	const name = args.document ? fileName(args.document) : undefined;
	const target = name ?? 'document';
	const catalog = args.filename
		? `filenames matching “${args.filename}”`
		: 'collection';
	if (!result || result.is_error) {
		let label: string;
		switch (call.name) {
			case 'search_collection':
				label = `${result ? 'Search' : 'Searching'}${query}`;
				break;
			case 'find_in_document':
				label = `${result ? 'Find' : 'Finding'}${query} in ${target}`;
				break;
			case 'read_document':
				label = `${result ? 'Read' : 'Reading'} ${target}`;
				break;
			case 'view_image':
				label = result ? 'View image' : 'Viewing image';
				break;
			case 'browse_collection':
				label = `${result ? 'Browse' : 'Browsing'} ${catalog}`;
				break;
			default:
				label = call.name.replaceAll('_', ' ') || 'Running tool';
		}
		return {
			...base,
			label,
			outcome: result
				? { kind: 'failed', message: result.text }
				: { kind: 'pending' },
		};
	}
	const outcome = result.activity;
	if (!outcome) throw new Error(`Missing activity for ${call.name}`);
	switch (outcome.kind) {
		case 'search':
			for (const { citation } of outcome.hits)
				names.set(citation.file_id, citation.file_name);
			return {
				...base,
				outcome,
				label: `Searched${query}`,
				hint: fileCount(outcome.hits.length, outcome.total_hits),
			};
		case 'find': {
			const citation = outcome.passages[0]?.citation;
			if (citation) names.set(citation.file_id, citation.file_name);
			const count = outcome.passages.length;
			return {
				...base,
				outcome,
				label: `${count ? 'Found' : 'Looked for'}${query} in ${citation?.file_name ?? target}`,
				hint: count
					? `${count} ${count === 1 ? 'match' : 'matches'}`
					: 'No matches',
			};
		}
		case 'read': {
			const { citation } = outcome.passage;
			names.set(citation.file_id, citation.file_name);
			return {
				...base,
				label: `Read ${citation.file_name}`,
				outcome: { kind: 'read', passages: [outcome.passage] },
			};
		}
		case 'figure': {
			const filename = fileName(outcome.figure.file_id);
			return {
				...base,
				outcome,
				label: `${outcome.image_supplied ? 'Viewed' : 'Requested'} ${figureLabel(outcome.figure.occurrence, filename)}`,
				hint: outcome.image_supplied ? undefined : 'Image not supplied',
			};
		}
		case 'browse':
			for (const file of outcome.files)
				if (file.name) names.set(file.id, file.name);
			return {
				...base,
				outcome,
				label: `Browsed ${catalog}`,
				hint: fileCount(outcome.files.length, outcome.total),
			};
	}
}

function sameExtraction(a: Citation, b: Citation) {
	return (
		a.collection_id === b.collection_id &&
		a.file_id === b.file_id &&
		a.revision === b.revision
	);
}

/** Preserve each operation at its original position. Only adjacent successful
 * passage reads can share a row, keyed by the first call even as it grows. */
export function projectTranscript(
	items: readonly TranscriptItem[],
	historyNames?: ReadonlyMap<string, string>,
) {
	const results = pairResults(items);
	// A live run can use earlier filenames without copying or mutating history's map.
	const names = new Map<string, string>();
	const blocks: TranscriptBlock[] = [];
	let citationOffset = 0;
	for (const item of items) {
		if (item.kind === 'tool_result') continue;
		if (item.kind === 'user_text' || item.kind === 'assistant_text') {
			if (item.kind === 'user_text') citationOffset = 0;
			blocks.push({ kind: 'item', key: item.key, item, citationOffset });
			citationOffset += item.answer_citations.length;
			continue;
		}
		const last = blocks.at(-1);
		const steps: ActivityStep[] = last?.kind === 'activity' ? last.steps : [];
		if (last?.kind !== 'activity')
			blocks.push({ kind: 'activity', key: item.key, steps });
		if (item.kind === 'reasoning') {
			steps.push({
				kind: 'reasoning',
				key: item.key,
				text: item.text,
				streaming: item.streaming,
			});
			continue;
		}
		const step = toolStep(item, results.get(item.key), names, historyNames);
		const prior = steps.at(-1);
		if (
			step.outcome.kind === 'read' &&
			prior?.kind === 'tool' &&
			prior.outcome.kind === 'read' &&
			sameExtraction(
				prior.outcome.passages[0].citation,
				step.outcome.passages[0].citation,
			)
		) {
			const count = prior.outcome.passages.push(step.outcome.passages[0]);
			prior.hint = `${count} passages`;
		} else {
			steps.push(step);
		}
	}
	return { turns: transcriptTurns(blocks), names };
}

/**
 * Group renderable blocks into turns: a question on its own, followed by the
 * reply it prompted. Everything after a question, activity included, belongs
 * to that reply until the next question.
 */
function transcriptTurns(blocks: TranscriptBlock[]): TranscriptTurn[] {
	const turns: TranscriptTurn[] = [];
	let current: TranscriptTurn | null = null;
	let awaitingReply = false;

	for (const block of blocks) {
		const isQuestion = block.kind === 'item' && block.item.kind === 'user_text';
		if (current === null || isQuestion || awaitingReply) {
			current = { key: block.key, blocks: [] };
			turns.push(current);
		}
		current.blocks.push(block);
		awaitingReply = isQuestion;
	}

	return turns;
}
