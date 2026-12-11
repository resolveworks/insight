import { listConversations } from '#lib/api/conversation.js';
import { dataKeys } from '#lib/invalidation.js';
import type { LayoutLoad } from './$types';

// The conversation list refreshes independently of the source reader.
export const load = (async ({ params, depends }) => {
	depends(dataKeys.conversations(params.collectionId));
	return { conversations: await listConversations(params.collectionId) };
}) satisfies LayoutLoad;
