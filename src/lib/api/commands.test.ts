import { searchCoverage } from '../../tests/fixtures/pipeline';
import { describe, it, expect, vi } from 'vitest';
import { mockIPC } from '@tauri-apps/api/mocks';
import { invalidate } from '$app/navigation';
import type { FileExtraction, FileMetadata } from '#lib/types/files.js';
import type { OcrPreferences } from '#lib/types/ocr.js';
import {
	collectionDisplayName,
	createCollection,
	getCollectionSharingStatus,
	joinCollection,
	listCollections,
	removeCollection,
	shareCollection,
} from './collection';
import {
	reextractFiles,
	getFile,
	getFileFigure,
	getFileExtraction,
	getImportCapabilities,
	getImportFailures,
	getPipelineProgress,
	listFiles,
	openFileOriginal,
	restoreFile,
	startImport,
	trashFile,
} from './file';
import {
	deleteConversation,
	listConversations,
	loadConversation,
	startChat,
} from './conversation';

const collection = {
	id: 'col1',
	name: 'Climate Research',
	file_count: 2,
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

const fileMetadata: FileMetadata = {
	name: 'report.pdf',
	membership: { state: 'active' },
	imported_by: 'a1b2c3d4e5f6',
	imported_at: '2024-01-15T10:30:00Z',
};

const fileSummary = {
	id: 'doc1',
	...fileMetadata,
	status: {
		status: 'selected',
		mime: 'application/pdf',
	},
	partially_indexed: false,
};

const fileWindow = {
	offset: 0,
	total: 1,
	files: [fileSummary],
	version: 'catalog-1',
};

const extraction: FileExtraction = {
	file_id: 'doc1',
	file: fileMetadata,
	revision: 'rev1',
	current_revision: 'rev2',
	created_at: '2024-01-16T10:30:00Z',
	figures: [{ occurrence: 0, href: 'plot', mime: 'image/png' }],
	diagnostics: { method: 'native' },
	markdown: '# Report\n\nCafé and 東京.',
};

const capabilities = {
	extensions: ['pdf', 'png'],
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
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it('removes a collection and re-reads the collection list', async () => {
		const command = vi.fn(() => null);
		mockIPC(command);

		await removeCollection('col1');
		expect(command).toHaveBeenCalledWith('remove_collection', {
			collectionId: 'col1',
		});
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
	});

	it('creates an invitation without re-reading the collection list', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'share_collection' &&
				commandArgs(args).collectionId === 'col1' &&
				!('writable' in commandArgs(args))
			)
				return 'invitation-123';
		});

		expect(await shareCollection('col1')).toBe('invitation-123');
		expect(invalidate).toHaveBeenCalledWith('app:sharing', true);
		expect(
			vi.mocked(invalidate).mock.calls.map(([resource]) => resource),
		).not.toContain('app:collections');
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

	it('joins a collection with a trimmed invitation and re-reads the collection list', async () => {
		const command = vi.fn(() => collection.id);
		mockIPC(command);

		expect(await joinCollection('  invitation-123  ')).toBe('col1');
		expect(command).toHaveBeenCalledWith('join_collection', {
			invitation: 'invitation-123',
		});
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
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

describe('File commands', () => {
	it('browses the active first window with an empty filename query', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'get_files') return fileWindow;
		});

		expect(await listFiles('col1', '')).toEqual(fileWindow);
		expect(invoked).toEqual([
			{
				cmd: 'get_files',
				args: {
					collectionId: 'col1',
					query: '',
					trashed: false,
					offset: 0,
					limit: 50,
				},
			},
		]);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('requests a bounded anchored window in the chosen membership view', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'get_files') return fileWindow;
		});

		await listFiles('col1', 'annual report', true, 25, 10, 'doc1');
		expect(invoked).toEqual([
			{
				cmd: 'get_files',
				args: {
					collectionId: 'col1',
					query: 'annual report',
					trashed: true,
					offset: 25,
					limit: 10,
					anchorFileId: 'doc1',
				},
			},
		]);
	});

	it('reads metadata and an immutable full extraction with multiple cited ranges', async () => {
		const ranges = [
			{ start_byte: 10, end_byte: 15 },
			{ start_byte: 20, end_byte: 26 },
		];
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'get_file') return fileMetadata;
			if (cmd === 'get_file_extraction') {
				invoked.push(args);
				return extraction;
			}
		});
		expect(await getFile('col1', 'doc1')).toEqual(fileMetadata);
		expect(await getFileExtraction('col1', 'doc1', 'rev1', ranges)).toEqual(
			extraction,
		);
		expect(invoked).toEqual([
			{ collectionId: 'col1', fileId: 'doc1', revision: 'rev1', ranges },
		]);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('requests a figure by revision and occurrence', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
		});

		await getFileFigure('col1', 'doc1', 'rev1', 2);
		expect(invoked).toEqual([
			{
				cmd: 'get_file_figure',
				args: {
					collectionId: 'col1',
					fileId: 'doc1',
					revision: 'rev1',
					occurrence: 2,
				},
			},
		]);
	});

	it('opens a file’s original without re-reading anything', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
			if (cmd === 'open_file_original') return null;
		});

		expect(await openFileOriginal('col1', 'doc1', 'rev1')).toBeUndefined();
		expect(invoked).toEqual([
			{
				cmd: 'open_file_original',
				args: { collectionId: 'col1', fileId: 'doc1', revision: 'rev1' },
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

	it('re-reads the collection and its files after a trash', async () => {
		mockIPC((cmd, args) => {
			if (
				cmd === 'trash_file' &&
				commandArgs(args).collectionId === 'col1' &&
				commandArgs(args).fileId === 'doc1'
			)
				return null;
		});

		await trashFile('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('does not re-read until the trash command resolves', async () => {
		let finish!: () => void;
		const invoked = vi.fn();
		mockIPC((cmd) => {
			if (cmd === 'trash_file') {
				invoked();
				return new Promise<void>((resolve) => {
					finish = resolve;
				});
			}
		});

		const pending = trashFile('col1', 'doc1');
		await vi.waitFor(() => expect(invoked).toHaveBeenCalled());
		expect(invalidate).not.toHaveBeenCalled();

		finish();
		await pending;
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('re-reads the collection and its files after a restore', async () => {
		mockIPC((cmd) => {
			if (cmd === 'restore_file') return null;
		});

		await restoreFile('col1', 'doc1');
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('does not re-read until the restore command resolves', async () => {
		let finish!: () => void;
		const invoked = vi.fn();
		mockIPC((cmd) => {
			if (cmd === 'restore_file') {
				invoked();
				return new Promise<void>((resolve) => {
					finish = resolve;
				});
			}
		});

		const pending = restoreFile('col1', 'doc1');
		await vi.waitFor(() => expect(invoked).toHaveBeenCalled());
		expect(invalidate).not.toHaveBeenCalled();

		finish();
		await pending;
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('re-reads the collection after creating another extraction', async () => {
		const invoked: unknown[] = [];
		mockIPC((cmd, args) => {
			if (cmd === 'reextract_files') {
				invoked.push(args);
				return 'new-revision';
			}
		});

		const preferences: OcrPreferences = {
			engine: 'tesseract',
			languages: ['eng', 'deu'],
			tessdata: 'best',
			paddle_model: null,
			detect_page_orientation: false,
		};
		expect(await reextractFiles('col1', ['doc1'], preferences)).toBe(
			'new-revision',
		);
		expect(invoked).toEqual([
			{ collectionId: 'col1', fileIds: ['doc1'], preferences },
		]);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('re-reads the collection and its files after an import', async () => {
		const invoked: Array<{ cmd: string; args: Record<string, unknown> }> = [];
		mockIPC((cmd, args) => {
			invoked.push({ cmd, args: commandArgs(args) });
		});

		await startImport('col1', ['/tmp/report.pdf']);
		expect(invoked).toEqual([
			{
				cmd: 'start_import',
				args: { paths: ['/tmp/report.pdf'], collectionId: 'col1' },
			},
		]);
		expect(invalidate).toHaveBeenCalledWith('app:collections', true);
		expect(invalidate).toHaveBeenCalledWith('app:collection:col1', true);
	});

	it('propagates a failed mutation without re-reading', async () => {
		mockIPC((cmd) => {
			if (cmd === 'trash_file') throw new Error('not writable');
		});

		await expect(trashFile('col1', 'doc1')).rejects.toThrow('not writable');
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('reads pipeline progress, including a retained import result, without arguments', async () => {
		const progress = [
			{
				collection_id: 'col1',
				revision: 3,
				listing_revision: 0,
				search: searchCoverage({ catalog: 'updating', evidence: 'updating' }),
				active: true,
				reextraction: null,
				import: null,
			},
			{
				collection_id: 'col2',
				revision: 9,
				listing_revision: 0,
				search: searchCoverage({ waiting: 1, partial: 2 }),
				active: false,
				reextraction: null,
				import: {
					id: 2,
					total: 3,
					done: 3,
					active: false,
					failed: 1,
					skipped: 0,
					first_error: null,
					reading: null,
				},
			},
		];
		mockIPC((cmd, args) => {
			if (cmd === 'get_pipeline_progress') {
				expect(commandArgs(args)).toEqual({});
				return progress;
			}
		});

		expect(await getPipelineProgress()).toEqual(progress);
		expect(invalidate).not.toHaveBeenCalled();
	});

	it('reads the latest failure details by collection', async () => {
		const failures = [{ path: '/tmp/report.pdf', message: 'invalid PDF' }];
		mockIPC((cmd, args) => {
			if (cmd === 'get_import_failures') {
				expect(commandArgs(args)).toEqual({ collectionId: 'col1' });
				return failures;
			}
		});

		expect(await getImportFailures('col1')).toEqual(failures);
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

	it('starts a chat without waiting on the conversation list', async () => {
		mockIPC((cmd, args) => {
			if (cmd === 'start_chat' && commandArgs(args).collectionId === 'col1')
				return view;
		});

		expect(await startChat('col1')).toEqual(view);
		expect(invalidate).not.toHaveBeenCalled();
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
		expect(invalidate).toHaveBeenCalledWith('app:conversations:col1', true);
	});
});
