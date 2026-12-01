import { describe, it, expect, vi } from 'vitest';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import {
	collectionDisplayName,
	createCollection,
	deleteCollection,
	getCollectionSharingStatus,
	importCollection,
	listCollections,
	shareCollection,
} from './collection';
import {
	findInDocument,
	getDocument,
	getDocumentFigure,
	getDocumentOutline,
	getImportCapabilities,
	getPipelineProgress,
	listDocuments,
	openDocumentOriginal,
	processPending,
	readDocument,
	resolveCitation,
	restoreDocument,
	retryExtraction,
	searchDocuments,
	startImport,
	trashDocument,
} from './document';
import {
	deleteConversation,
	listConversations,
	loadConversation,
	startChat,
} from './conversation';

const collection = {
	id: 'col1',
	name: 'Climate Research',
	document_count: 2,
	total_units: 10,
};

const sharingStatus = {
	sync_running: true,
	network: 'online',
	connected_peers: 1,
	known_peers: 3,
	last_sync: {
		peer: 'a1b2c3d4',
		finished_at: '2024-01-15T10:30:00Z',
		entries_received: 4,
		entries_sent: 2,
		error: null,
	},
};

const documentSummary = {
	id: 'doc1',
	name: 'report.pdf',
	membership: { state: 'active' },
	imported_by: 'a1b2c3d4e5f6',
	imported_at: '2024-01-15T10:30:00Z',
	status: {
		status: 'ready',
		mime: 'application/pdf',
		units: { kind: 'page', total: 12 },
	},
	partially_indexed: false,
};

const documentPage = { total: 1, documents: [documentSummary] };

const outline = {
	document_id: 'doc1',
	name: 'report.pdf',
	revision: 'rev1',
	mime: 'application/pdf',
	units: { kind: 'page', total: 12 },
	locations: [{ number: 1, start: 0, end: 10, sheet: null }],
	figures: [{ occurrence: 0, mime: 'image/png', unit: 1 }],
	diagnostics: { method: 'native' },
	text_bytes: 10,
	partially_indexed: false,
};

const citation = {
	collection_id: 'col1',
	document_id: 'doc1',
	document_name: 'report.pdf',
	revision: 'rev1',
	start_byte: 0,
	end_byte: 6,
};

const passage = {
	citation,
	segments: [{ text: 'Report', highlight: true }],
	unit_kind: 'page',
	labels: [{ number: 1 }],
	total_bytes: 10,
	has_more_before: false,
	has_more_after: true,
	figures: [],
};

const capabilities = {
	extensions: ['pdf', 'png'],
	max_original_bytes: 512 * 1024 * 1024,
};

function commandArgs(args: unknown): Record<string, unknown> {
	return (args ?? {}) as Record<string, unknown>;
}

describe('Collection commands', () => {
	it('lists collections without re-reading anything', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_collections') return [collection];
		});

		expect(await listCollections()).toEqual([collection]);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('creates a collection and re-reads the collection list', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'create_collection' &&
				commandArgs(args).name === 'Climate Research'
			)
				return collection;
		});

		expect(await createCollection('Climate Research')).toEqual(collection);
		expect(invalidate).toHaveBeenCalledWith('app:collections');
	});

	it('deletes a collection and re-reads the collection list', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'delete_collection' &&
				commandArgs(args).collectionId === 'col1'
			)
				return null;
		});

		await deleteCollection('col1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
	});

	it('creates a collaboration ticket without re-reading the collection list', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'share_collection' &&
				commandArgs(args).collectionId === 'col1' &&
				!('writable' in commandArgs(args))
			)
				return 'ticket-123';
		});

		expect(await shareCollection('col1')).toBe('ticket-123');
		expect(invalidate).toHaveBeenCalledWith('app:sharing');
		expect(invalidate).not.toHaveBeenCalledWith('app:collections');
	});

	it('reads sharing status without re-reading anything', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'get_collection_sharing_status' &&
				commandArgs(args).collectionId === 'col1'
			)
				return sharingStatus;
		});

		expect(await getCollectionSharingStatus('col1')).toEqual(sharingStatus);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('imports a trimmed ticket and re-reads the collection list', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'import_collection' &&
				commandArgs(args).ticket === 'ticket-123'
			)
				return collection.id;
		});

		expect(await importCollection('  ticket-123  ')).toBe('col1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
	});

	it('propagates a failed create without re-reading', async () => {
		mockIPC((cmd) => {
			if (cmd === 'create_collection') throw new Error('disk full');
		});

		await expect(createCollection('Climate Research')).rejects.toThrow(
			'disk full',
		);
		expect(invalidate).not.toHaveBeenCalled();
	});
});

describe('Collection display names', () => {
	it('uses a named collection’s own name', () => {
		expect(collectionDisplayName(collection)).toBe('Climate Research');
	});

	it('names a pending collection after its id prefix', () => {
		expect(collectionDisplayName({ ...collection, name: null })).toBe(
			'Shared collection col1',
		);
	});
});

describe('Document commands', () => {
	it('lists the active first page by default', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'get_documents') return documentPage;
		});

		expect(await listDocuments('col1')).toEqual(documentPage);
		expect(invoked).toEqual([
			{
				cmd: 'get_documents',
				args: {
					collectionId: 'col1',
					includeTrashed: false,
					offset: 0,
					limit: 50,
				},
			},
		]);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('requests an explicit membership view and bounded page', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'get_documents') return documentPage;
		});

		await listDocuments('col1', true, 25, 10);
		expect(invoked).toEqual([
			{
				cmd: 'get_documents',
				args: {
					collectionId: 'col1',
					includeTrashed: true,
					offset: 25,
					limit: 10,
				},
			},
		]);
	});

	it('reads a summary and a document outline', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_document') return documentSummary;
			if (cmd === 'get_document_outline') return outline;
		});

		expect(await getDocument('col1', 'doc1')).toEqual(documentSummary);
		expect(await getDocumentOutline('col1', 'doc1')).toEqual(outline);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('reads a bounded passage against its revision', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'read_document') return passage;
		});

		expect(await readDocument('col1', 'doc1', 'rev1', 10, 20)).toEqual(passage);
		expect(invoked).toEqual([
			{
				cmd: 'read_document',
				args: {
					collectionId: 'col1',
					documentId: 'doc1',
					revision: 'rev1',
					startByte: 10,
					maxBytes: 20,
				},
			},
		]);
	});

	it('resolves a citation with bounded context', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'resolve_citation') return passage;
		});

		expect(await resolveCitation('col1', citation, 512)).toEqual(passage);
		expect(invoked).toEqual([
			{
				cmd: 'resolve_citation',
				args: { collectionId: 'col1', citation, contextBytes: 512 },
			},
		]);
	});

	it('finds literal occurrences in the complete evidence', async () => {
		mockIPC((cmd) => {
			if (cmd === 'find_in_document') return [passage];
		});

		expect(await findInDocument('col1', 'doc1', 'Report', 10, 128)).toEqual([
			passage,
		]);
	});

	it('ranks search hits', async () => {
		const response = { total_hits: 1, hits: [] };
		mockIPC((cmd) => {
			if (cmd === 'search_documents') return response;
		});

		expect(await searchDocuments('col1', 'emissions', 20)).toEqual(response);
	});

	it('loads a figure as raw bytes', async () => {
		const bytes = new ArrayBuffer(4);
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'get_document_figure') return bytes;
		});

		expect(await getDocumentFigure('col1', 'doc1', 'rev1', 2)).toBe(bytes);
		expect(invoked).toEqual([
			{
				cmd: 'get_document_figure',
				args: {
					collectionId: 'col1',
					documentId: 'doc1',
					revision: 'rev1',
					occurrence: 2,
				},
			},
		]);
	});

	it('opens a document’s original without re-reading anything', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'open_document_original') return null;
		});

		expect(await openDocumentOriginal('col1', 'doc1')).toBeUndefined();
		expect(invoked).toEqual([
			{
				cmd: 'open_document_original',
				args: { collectionId: 'col1', documentId: 'doc1' },
			},
		]);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('reads the extractor’s actual import capabilities', async () => {
		mockIPC((cmd) => {
			if (cmd === 'get_import_capabilities') return capabilities;
		});

		expect(await getImportCapabilities()).toEqual(capabilities);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('re-reads the collection and its documents after a trash', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'trash_document' &&
				commandArgs(args).collectionId === 'col1' &&
				commandArgs(args).documentId === 'doc1'
			)
				return null;
		});

		await trashDocument('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('does not re-read until the trash command resolves', async () => {
		let finish!: () => void;
		const invoked = vi.fn();
		mockIPC((cmd) => {
			if (cmd === 'trash_document') {
				invoked();
				return new Promise<void>((resolve) => {
					finish = resolve;
				});
			}
		});

		const pending = trashDocument('col1', 'doc1');
		await vi.waitFor(() => expect(invoked).toHaveBeenCalled());
		expect(invalidate).not.toHaveBeenCalled();

		finish();
		await pending;
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('re-reads the collection and its documents after a restore', async () => {
		mockIPC((cmd) => {
			if (cmd === 'restore_document') return null;
		});

		await restoreDocument('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('does not re-read until the restore command resolves', async () => {
		let finish!: () => void;
		const invoked = vi.fn();
		mockIPC((cmd) => {
			if (cmd === 'restore_document') {
				invoked();
				return new Promise<void>((resolve) => {
					finish = resolve;
				});
			}
		});

		const pending = restoreDocument('col1', 'doc1');
		await vi.waitFor(() => expect(invoked).toHaveBeenCalled());
		expect(invalidate).not.toHaveBeenCalled();

		finish();
		await pending;
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('re-reads the collection after an explicit extraction retry', async () => {
		mockIPC((cmd) => {
			if (cmd === 'retry_extraction') return null;
		});

		await retryExtraction('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('re-reads the collection after processing a pending original', async () => {
		mockIPC((cmd) => {
			if (cmd === 'process_pending') return null;
		});

		await processPending('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('re-reads the collection and its documents after an import', async () => {
		const report = {
			accepted: [
				{
					path: '/tmp/report.pdf',
					document_id: 'doc1',
					duplicate: false,
					name: 'report.pdf',
					summary: documentSummary,
				},
			],
			failed: [{ path: '/tmp/bad.xyz', message: 'unsupported input' }],
		};
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'start_import') return report;
		});

		expect(await startImport('col1', ['/tmp/report.pdf'])).toEqual(report);
		expect(invoked).toEqual([
			{
				cmd: 'start_import',
				args: { paths: ['/tmp/report.pdf'], collectionId: 'col1' },
			},
		]);
		expect(invalidate).toHaveBeenCalledWith('app:collections');
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1');
	});

	it('propagates a failed mutation without re-reading', async () => {
		mockIPC((cmd) => {
			if (cmd === 'trash_document') throw new Error('not writable');
		});

		await expect(trashDocument('col1', 'doc1')).rejects.toThrow('not writable');
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('reads active pipeline progress without re-reading page data', async () => {
		const progress = [
			{
				collection_id: 'col1',
				store: { pending: 1, active: 0, completed: 0, failed: 0 },
				extract: { pending: 0, active: 0, completed: 0, failed: 0 },
				index: { pending: 0, active: 0, completed: 0, failed: 0 },
			},
		];
		mockIPC((cmd) => {
			if (cmd === 'get_pipeline_progress') return progress;
		});

		expect(await getPipelineProgress()).toEqual(progress);
		expect(invalidate).not.toHaveBeenCalled();
	});
});

describe('Conversation commands', () => {
	const summary = { id: 'c1', title: 'Climate research' };
	const view = {
		id: 'c1',
		collection_id: 'col1',
		title: 'Climate research',
		transcript: [],
	};

	it('lists and loads conversations without re-reading the list', async () => {
		mockIPC((cmd, args) => {
			if (cmd === 'list_conversations') return [summary];
			if (
				cmd === 'load_conversation' &&
				commandArgs(args).conversationId === 'c1'
			)
				return view;
		});

		expect(await listConversations('col1')).toEqual([summary]);
		expect(await loadConversation('col1', 'c1')).toEqual(view);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('re-reads the conversation list after starting a chat', async () => {
		mockIPC((cmd, args) => {
			if (cmd === 'start_chat' && commandArgs(args).collectionId === 'col1')
				return view;
		});

		expect(await startChat('col1')).toEqual(view);
		expect(invalidate).toHaveBeenCalledWith('app:conversations:col1');
	});

	it('re-reads the conversation list after deleting a conversation', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'delete_conversation' &&
				commandArgs(args).conversationId === 'c1'
			)
				return null;
		});

		await deleteConversation('col1', 'c1');
		expect(invalidate).toHaveBeenCalledWith('app:conversations:col1');
	});
});
