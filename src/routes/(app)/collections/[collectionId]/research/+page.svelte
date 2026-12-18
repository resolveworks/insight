<script lang="ts">
	import { goto, snapshot } from '$app/navigation';
	import { tick } from 'svelte';
	import type { PageProps } from './$types';
	import Alert from '#lib/components/Alert.svelte';
	import Chat from '#lib/components/Chat.svelte';
	import ConversationSidebar from '#lib/components/ConversationSidebar.svelte';
	import LoadingSpinner from '#lib/components/LoadingSpinner.svelte';
	import SplitPane from '#lib/components/SplitPane.svelte';
	import { documentCountLabel } from '#lib/api/collection.js';
	import { isProviderReady } from '#lib/api/provider.js';
	import { researchHref } from '#lib/chat/citation-link.js';
	import { isNormalClick } from '#lib/navigation/links.js';
	import { pipelineProgressFor } from '#lib/pipeline.svelte.js';
	import * as chat from '#lib/stores/conversations.svelte.js';
	import SourcePreview from './SourcePreview.svelte';

	let { data }: PageProps = $props();

	const collection = $derived(data.collection);
	const collectionId = $derived(data.collection.id);
	const conversations = $derived(data.conversations);
	const providerReady = $derived(isProviderReady(data.provider));
	const activeCollectionId = $derived(chat.getActiveCollectionId());
	const selected = $derived(chat.getSelected());
	const progress = $derived(pipelineProgressFor(collectionId));
	const search = $derived(progress?.search);
	const evidenceNotices = {
		checking: 'Checking document search… Results aren’t ready yet.',
		incomplete:
			'Document search is incomplete. Some available text couldn’t be made searchable.',
	} as const;
	const evidenceNotice = $derived.by(() => {
		if (!search || search.evidence === 'ready') return null;
		// The shared import bar covers routine updates for the whole batch.
		if (search.evidence === 'updating')
			return progress?.import?.active
				? null
				: 'Updating document search… Results may be incomplete.';
		return evidenceNotices[search.evidence];
	});
	const unnamed = $derived(search?.unnamed ?? 0);
	const waiting = $derived(search?.waiting ?? 0);
	const partial = $derived(search?.partial ?? 0);

	// Conversation history is local: bind it as soon as the collection is
	// known, independent of the chat provider. Only the main pane is gated.
	$effect(() => {
		void chat.initialize(collectionId, conversations);
	});

	let scrollElement = $state<HTMLElement>();
	let composer = $state<HTMLTextAreaElement>();

	async function startConversation() {
		chat.newConversation();
		await tick();
		composer?.focus();
	}

	function activity() {
		return (
			scrollElement?.querySelectorAll<HTMLDetailsElement>(
				'[data-activity-key] > details',
			) ?? []
		);
	}

	snapshot({
		capture: () => ({
			conversation: selected?.id ?? null,
			scrollTop: scrollElement?.scrollTop ?? 0,
			openSteps: Array.from(activity())
				.filter((step) => step.open)
				.map((step) => step.parentElement!.dataset.activityKey!),
		}),
		restore: ({ conversation, scrollTop, openSteps }) => {
			void (async () => {
				void chat.initialize(collectionId, conversations);
				if (
					conversation &&
					conversations.some(({ id }) => id === conversation)
				) {
					await chat.selectConversation(conversation);
				} else if (conversation === null) {
					chat.newConversation();
				}
				await tick();
				const element = scrollElement;
				if (!element || selected?.id !== conversation) return;
				const open = new Set(openSteps);
				for (const step of activity())
					step.open = open.has(step.parentElement!.dataset.activityKey!);
				// Run after Chat's initial scroll-to-end effect.
				requestAnimationFrame(() => {
					element.scrollTop = scrollTop;
				});
			})();
		},
	});

	const workspaceHref = $derived(researchHref(collectionId));
	let sourceTrigger = $state.raw<{
		link: HTMLAnchorElement;
		conversation: typeof selected;
	} | null>(null);
	let previewViewport = $state<HTMLDivElement>();
	let landing = $state(0);

	// The answer renderer and the activity list both emit real links. Handle
	// just our own in-workspace source addresses, leaving modified clicks and
	// ordinary Markdown links up to the browser.
	function sourceLinks(node: HTMLElement) {
		function click(event: MouseEvent) {
			if (!isNormalClick(event) || !(event.target instanceof Element)) return;
			const link = event.target.closest<HTMLAnchorElement>(
				'a[href]:not([target])',
			);
			const href = link?.getAttribute('href');
			if (!link || !href?.startsWith(`${workspaceHref}?source=`)) return;
			event.preventDefault();
			sourceTrigger = { link, conversation: selected };
			// Re-selecting the same quote returns to its highlight after scrolling.
			if (href === workspaceHref + data.source?.query) landing++;
			// The query selects a pane, not a different conversation or page.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			void goto(href, { replace: true, reset: false }).then(() => {
				if (event.detail === 0 && sourceTrigger?.link === link)
					previewViewport?.focus({ preventScroll: true });
			});
		}
		node.addEventListener('click', click);
		return () => node.removeEventListener('click', click);
	}

	// A history selection can still be loading when the reader opens a source
	// in the previous transcript. Deep links have no conversation trigger.
	$effect(() => {
		if (!data.source) sourceTrigger = null;
		else if (sourceTrigger && sourceTrigger.conversation !== selected)
			closeSource();
	});

	function closeSource() {
		const link = sourceTrigger?.link;
		if (link && scrollElement?.contains(link))
			link.focus({ preventScroll: true });
		// The trigger can be gone (deep link) or hidden (collapsed activity).
		if (!link || document.activeElement !== link)
			scrollElement?.focus({ preventScroll: true });
		sourceTrigger = null;
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved Research path
		void goto(workspaceHref, { replace: true, reset: false });
	}

	function handleDelete(id: string) {
		void chat.deleteConversation(
			id,
			conversations.filter((conversation) => conversation.id !== id),
		);
	}
</script>

<SplitPane hideSidebar={!!data.source}>
	{#snippet sidebar()}
		<!-- This collection's conversation history, always local -->
		{#if activeCollectionId === collectionId}
			<ConversationSidebar
				{conversations}
				activeId={selected?.id ?? null}
				onSelect={(id) => chat.selectConversation(id)}
				onNew={startConversation}
				onDelete={handleDelete}
			/>
		{:else}
			<div class="flex h-full items-center justify-center text-neutral-400">
				<LoadingSpinner size="lg" ariaLabel="Loading conversations" />
			</div>
		{/if}
	{/snippet}

	<div class="flex h-full">
		<div class="flex min-w-0 flex-1 flex-col" {@attach sourceLinks}>
			{#if evidenceNotice || unnamed > 0 || waiting > 0 || partial > 0}
				<div class="mx-auto w-full max-w-2xl px-3 pt-3 sm:px-6">
					<Alert variant="warning">
						{#if evidenceNotice}<p>{evidenceNotice}</p>{/if}
						{#if unnamed > 0}
							<p>
								Waiting for filenames to sync for {documentCountLabel(unnamed)}.
							</p>
						{/if}
						{#if waiting > 0}
							<p>
								Text for {documentCountLabel(waiting)} isn’t available on this device
								yet.
							</p>
						{/if}
						{#if partial > 0}
							<p>
								Only part of the text is searchable for {documentCountLabel(
									partial,
								)}.
							</p>
						{/if}
					</Alert>
				</div>
			{/if}
			<!-- Chat points at Settings when no model is configured -->
			{#if activeCollectionId !== collectionId || !selected}
				<div class="flex h-full items-center justify-center text-neutral-400">
					<LoadingSpinner size="lg" ariaLabel="Loading collection" />
				</div>
			{:else}
				<div class="min-h-0 flex-1">
					{#key selected}
						<Chat
							{collection}
							conversation={selected}
							{providerReady}
							bind:scrollElement
							bind:composer
						/>
					{/key}
				</div>
			{/if}
		</div>
		{#if data.source}
			{#key [collectionId, data.source.query, landing]}
				<SourcePreview
					{collectionId}
					content={data.source.content}
					onclose={closeSource}
					bind:scrollContainer={previewViewport}
				/>
			{/key}
		{/if}
	</div>
</SplitPane>
