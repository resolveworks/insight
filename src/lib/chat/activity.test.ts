import { describe, it, expect } from 'vitest';
import {
	argumentLines,
	formatResult,
	reasoningPreview,
	sentenceCase,
	toolLabel,
	transcriptBlocks,
	transcriptTurns,
} from './activity.js';
import type {
	EvidenceRef,
	PassageRef,
	TranscriptItem,
	TranscriptKind,
} from '#lib/types/chat.js';

function item(
	key: string,
	kind: TranscriptKind,
	fields: Partial<TranscriptItem> = {},
): TranscriptItem {
	return {
		key,
		kind,
		name: '',
		text: '',
		provisional: false,
		is_error: false,
		streaming: false,
		evidence: [],
		answer_citations: [],
		...fields,
	};
}

/** One typed evidence reference, as the backend attaches to a tool result. */
function evidence(number: number, quote?: string): PassageRef {
	return {
		citation: {
			collection_id: 'col1',
			document_id: `doc-${number}`,
			document_name: `report-${number}.pdf`,
			revision: 'rev-1',
			start_byte: number * 100,
			end_byte: number * 100 + 42,
		},
		...(quote === undefined ? {} : { quote }),
	};
}

const searchCall = (key: string, query = 'climate') =>
	item(key, 'tool_call', {
		name: 'search_collection',
		text: JSON.stringify({ query }, null, 2),
	});

const searchResult = (key: string, refs: EvidenceRef[], isError = false) =>
	item(key, 'tool_result', {
		name: 'search_collection',
		text: JSON.stringify({ total_hits: refs.length }),
		evidence: refs,
		is_error: isError,
	});

describe('transcriptBlocks', () => {
	it('pairs a call with its result into a single step', () => {
		const blocks = transcriptBlocks([
			item('0-0', 'user_text', { text: 'Question' }),
			searchCall('1-0'),
			searchResult('2-0', [evidence(1), evidence(2)]),
		]);

		expect(blocks.map((block) => block.kind)).toEqual(['item', 'activity']);
		const activity = blocks[1];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps).toHaveLength(1);
		expect(activity.steps[0]).toMatchObject({
			kind: 'tool',
			key: '1-0',
			label: 'Search collection for “climate”',
			hint: '2 references',
			executing: false,
			isError: false,
		});
	});

	it('pairs same-name calls FIFO', () => {
		const blocks = transcriptBlocks([
			searchCall('1-0', 'first'),
			searchCall('1-1', 'second'),
			searchResult('2-0', [evidence(1)]),
			searchResult('2-1', [evidence(1), evidence(2), evidence(3)]),
		]);

		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps).toHaveLength(2);
		expect(activity.steps[0]).toMatchObject({
			label: 'Search collection for “first”',
			hint: '1 reference',
		});
		expect(activity.steps[1]).toMatchObject({
			label: 'Search collection for “second”',
			hint: '3 references',
		});
	});

	it('keeps a call without a result executing', () => {
		const blocks = transcriptBlocks([searchCall('1-0')]);

		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps[0]).toMatchObject({
			executing: true,
			resultText: null,
			hint: null,
			evidence: [],
		});
	});

	it('carries the result’s typed evidence onto its step', () => {
		const blocks = transcriptBlocks([
			item('1-0', 'tool_call', {
				name: 'read_document',
				text: JSON.stringify({ document: 'doc-1' }, null, 2),
			}),
			item('2-0', 'tool_result', {
				name: 'read_document',
				text: JSON.stringify({ citation: {} }),
				evidence: [evidence(1, 'naïve café')],
			}),
		]);

		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps[0]).toMatchObject({
			hint: '1 reference',
			evidence: [evidence(1, 'naïve café')],
		});
	});

	it('does not infer references or counts from the result text', () => {
		const blocks = transcriptBlocks([
			item('1-0', 'tool_call', {
				name: 'search_collection',
				text: JSON.stringify({ query: 'climate' }, null, 2),
			}),
			item('2-0', 'tool_result', {
				name: 'search_collection',
				// An output that looks exactly like a citation, with no typed
				// evidence attached: nothing is derived from its text.
				text: JSON.stringify({
					total_hits: 1,
					hits: [
						{
							match_count: 7,
							passage: {
								handle: 'p0-1',
								citation: evidence(1).citation,
								segments: [{ text: 'climate', highlight: true }],
							},
						},
					],
				}),
			}),
		]);

		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps[0]).toMatchObject({ hint: null, evidence: [] });
	});

	it('gives a failed result no hint even when it carries references', () => {
		const blocks = transcriptBlocks([
			searchCall('1-0'),
			searchResult('2-0', [evidence(1)], true),
		]);

		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps[0]).toMatchObject({ hint: null, isError: true });
	});

	it('groups a contiguous reasoning and tool run into one trail', () => {
		const blocks = transcriptBlocks([
			item('1-0', 'reasoning', { text: 'Looking around', streaming: true }),
			searchCall('1-1'),
			searchResult('2-0', [evidence(1)]),
			item('3-0', 'assistant_text', { text: 'Answer' }),
		]);

		expect(blocks.map((block) => block.kind)).toEqual(['activity', 'item']);
		const activity = blocks[0];
		if (activity.kind !== 'activity') throw new Error('expected activity');
		expect(activity.steps.map((step) => step.kind)).toEqual([
			'reasoning',
			'tool',
		]);
		expect(activity.key).toBe('1-0');

		const answer = blocks[1];
		if (answer.kind !== 'item') throw new Error('expected item');
		expect(answer.item.text).toBe('Answer');
	});

	it('starts a new trail after a prose block', () => {
		const blocks = transcriptBlocks([
			searchCall('1-0'),
			searchResult('2-0', []),
			item('3-0', 'assistant_text', { text: 'Answer' }),
			searchCall('4-0', 'again'),
		]);

		expect(blocks.map((block) => block.kind)).toEqual([
			'activity',
			'item',
			'activity',
		]);
	});
});

describe('transcriptTurns', () => {
	it('splits a question from the activity and answer that follow it', () => {
		const blocks = transcriptBlocks([
			item('0-0', 'user_text', { text: 'Question' }),
			searchCall('1-0'),
			searchResult('2-0', [evidence(1)]),
			item('3-0', 'assistant_text', { text: 'Answer' }),
		]);

		const turns = transcriptTurns(blocks);

		expect(turns.map((turn) => turn.key)).toEqual(['0-0', '1-0']);
		expect(turns[0].blocks.map((block) => block.kind)).toEqual(['item']);
		expect(turns[1].blocks.map((block) => block.kind)).toEqual([
			'activity',
			'item',
		]);
	});

	it('keeps text, tool and text in one reply turn', () => {
		const blocks = transcriptBlocks([
			item('0-0', 'assistant_text', { text: 'First' }),
			searchCall('1-0'),
			searchResult('2-0', [evidence(1)]),
			item('3-0', 'assistant_text', { text: 'Second' }),
		]);

		const turns = transcriptTurns(blocks);

		expect(turns).toHaveLength(1);
		expect(turns[0].key).toBe('0-0');
		expect(turns[0].blocks).toEqual(blocks);
	});

	it('gives each of two consecutive questions its own turn', () => {
		const blocks = transcriptBlocks([
			item('0-0', 'user_text', { text: 'First question' }),
			item('1-0', 'user_text', { text: 'Second question' }),
			searchCall('2-0'),
			searchResult('3-0', [evidence(1)]),
			item('4-0', 'assistant_text', { text: 'Answer' }),
		]);

		const turns = transcriptTurns(blocks);

		expect(turns.map((turn) => turn.key)).toEqual(['0-0', '1-0', '2-0']);
		expect(turns[0].blocks.map((block) => block.key)).toEqual(['0-0']);
		expect(turns[1].blocks.map((block) => block.key)).toEqual(['1-0']);
		expect(turns[2].blocks.map((block) => block.key)).toEqual(['2-0', '4-0']);
	});

	it('puts a leading tool call in its own turn before the question', () => {
		const blocks = transcriptBlocks([
			searchCall('0-0'),
			searchResult('1-0', []),
			item('2-0', 'user_text', { text: 'Question' }),
		]);

		const turns = transcriptTurns(blocks);

		expect(turns.map((turn) => turn.key)).toEqual(['0-0', '2-0']);
		expect(turns[0].blocks.map((block) => block.kind)).toEqual(['activity']);
		expect(turns[1].blocks.map((block) => block.kind)).toEqual(['item']);
	});

	it('yields no turns for an empty transcript', () => {
		expect(transcriptTurns([])).toEqual([]);
	});

	it('preserves every block in order across turns', () => {
		const blocks = transcriptBlocks([
			item('0-0', 'user_text', { text: 'Question' }),
			item('1-0', 'reasoning', { text: 'Thinking' }),
			searchCall('1-1'),
			searchResult('2-0', [evidence(1)]),
			item('3-0', 'assistant_text', { text: 'Answer' }),
			item('4-0', 'user_text', { text: 'Follow-up' }),
			item('5-0', 'assistant_text', { text: 'Reply' }),
		]);

		const turns = transcriptTurns(blocks);

		expect(turns.flatMap((turn) => turn.blocks)).toEqual(blocks);
	});
});

describe('toolLabel', () => {
	it('labels a search with its quoted query', () => {
		expect(toolLabel('search_collection', '{"query":"climate budget"}')).toBe(
			'Search collection for “climate budget”',
		);
	});

	it('labels a find with its quoted query and document scope', () => {
		expect(
			toolLabel(
				'find_in_document',
				'{"query":"climate budget","document":"doc-1"}',
			),
		).toBe('Find “climate budget” in document');
	});

	it('labels a document read generically', () => {
		expect(
			toolLabel('read_document', '{"document":"doc-1","offset":400}'),
		).toBe('Read document');
	});

	it('labels the document listing', () => {
		expect(toolLabel('list_documents', '{}')).toBe('List documents');
	});

	it('sentence-cases an unknown tool and renders its arguments as pairs', () => {
		expect(
			toolLabel('web_fetch', '{"url":"https://example.com","depth":2}'),
		).toBe('Web fetch: url: https://example.com, depth: 2');
	});

	it('renders unparseable arguments verbatim after the tool name', () => {
		expect(toolLabel('ask_model', 'not json')).toBe('Ask model: not json');
	});
});

describe('argumentLines', () => {
	it('renders scalar arguments as key/value lines and objects pretty-printed', () => {
		const args = argumentLines('{"query":"climate","filters":{"year":2024}}');

		expect(args.parseable).toBe(true);
		expect(args.truncated).toBe(false);
		expect(args.lines).toEqual([
			{ key: 'query', value: 'climate' },
			{ key: 'filters', value: '{\n  "year": 2024\n}' },
		]);
	});

	it('truncates a long string value and flags it', () => {
		const long = 'a'.repeat(200);
		const args = argumentLines(JSON.stringify({ body: long }));

		expect(args.truncated).toBe(true);
		expect(args.lines[0].value).toHaveLength(161);
		expect(args.lines[0].value.endsWith('…')).toBe(true);
	});

	it('reports unparseable arguments instead of inventing lines', () => {
		expect(argumentLines('not json')).toEqual({
			lines: [],
			truncated: false,
			parseable: false,
		});
	});
});

describe('formatResult', () => {
	it('pretty-prints JSON', () => {
		expect(formatResult('{"hits":[]}')).toBe('{\n  "hits": []\n}');
	});

	it('leaves a non-JSON message as it arrived', () => {
		expect(formatResult('search query failed')).toBe('search query failed');
	});
});

describe('reasoningPreview', () => {
	it('collapses whitespace to one line', () => {
		expect(reasoningPreview('First line\n\n  second\tline ')).toBe(
			'First line second line',
		);
	});
});

describe('sentenceCase', () => {
	it('capitalises only the first word of a snake_case name', () => {
		expect(sentenceCase('list_related_documents')).toBe(
			'List related documents',
		);
	});
});
