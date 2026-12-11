<script lang="ts">
	import { goto, snapshot } from '$app/navigation';
	import { tick } from 'svelte';
	import type { PageProps } from './$types';
	import Chat from '#lib/components/Chat.svelte';
	import ConversationSidebar from '#lib/components/ConversationSidebar.svelte';
	import LoadingSpinner from '#lib/components/LoadingSpinner.svelte';
	import SplitPane from '#lib/components/SplitPane.svelte';
	import { isProviderReady } from '#lib/api/provider.js';
	import { researchHref } from '#lib/chat/citation-link.js';
	import { isNormalClick } from '#lib/navigation/links.js';
	import * as chat from '#lib/stores/conversations.svelte.js';
	import SourcePreview from './SourcePreview.svelte';

	let { data }: PageProps = $props();

	const collection = $derived(data.collection);
	const collectionId = $derived(data.collection.id);
	const conversations = $derived(data.conversations);
	const providerReady = $derived(isProviderReady(data.provider));
	const activeCollectionId = $derived(chat.getActiveCollectionId());
	const activeId = $derived(chat.getActiveId());

	// Conversation history is local: bind it as soon as the collection is
	// known, independent of the chat provider. Only the main pane is gated.
	$effect(() => {
		void chat.initialize(collectionId, conversations);
	});

	let scrollElement = $state<HTMLElement>();

	function activity() {
		return (
			scrollElement?.querySelectorAll<HTMLDetailsElement>(
				'[data-activity-key] > details',
			) ?? []
		);
	}

	snapshot({
		capture: () => ({
			conversation: chat.getActiveId(),
			scrollTop: scrollElement?.scrollTop ?? 0,
			openSteps: Array.from(activity())
				.filter((step) => step.open)
				.map((step) => step.parentElement!.dataset.activityKey!),
		}),
		restore: ({ conversation, scrollTop, openSteps }) => {
			void (async () => {
				const collection = collectionId;
				await chat.initialize(collection, conversations);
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
				if (!element) return;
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
	let sourceTrigger: HTMLAnchorElement | null = null;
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
			sourceTrigger = link;
			// Re-selecting the same quote returns to its highlight after scrolling.
			if (href === workspaceHref + data.source?.query) landing++;
			// The query selects a pane, not a different conversation or page.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			void goto(href, { replace: true, reset: false }).then(() => {
				if (event.detail === 0 && sourceTrigger === link)
					previewViewport?.focus({ preventScroll: true });
			});
		}
		node.addEventListener('click', click);
		return () => node.removeEventListener('click', click);
	}

	function closeSource() {
		if (sourceTrigger && scrollElement?.contains(sourceTrigger))
			sourceTrigger.focus({ preventScroll: true });
		// The trigger can be gone (deep link) or hidden (collapsed activity).
		if (!sourceTrigger || document.activeElement !== sourceTrigger)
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

<SplitPane>
	{#snippet sidebar()}
		<!-- This collection's conversation history, always local -->
		{#if activeCollectionId === collectionId}
			<ConversationSidebar
				{conversations}
				{activeId}
				onSelect={(id) => chat.selectConversation(id)}
				onNew={() => chat.newConversation()}
				onDelete={handleDelete}
			/>
		{:else}
			<div class="flex h-full items-center justify-center text-neutral-400">
				<LoadingSpinner size="lg" ariaLabel="Loading conversations" />
			</div>
		{/if}
	{/snippet}

	<div class="flex h-full">
		<div class="min-w-0 flex-1" {@attach sourceLinks}>
			<!-- Chat points at Settings when no model is configured -->
			{#if activeCollectionId !== collectionId || !collection}
				<div class="flex h-full items-center justify-center text-neutral-400">
					<LoadingSpinner size="lg" ariaLabel="Loading collection" />
				</div>
			{:else}
				<Chat {collection} {providerReady} bind:scrollElement />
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
