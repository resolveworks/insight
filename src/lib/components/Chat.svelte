<script lang="ts">
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import Button from './Button.svelte';
	import ButtonLink from './ButtonLink.svelte';
	import Input from './Input.svelte';
	import Alert from './Alert.svelte';
	import EmptyState from './EmptyState.svelte';
	import ActivityStepView from './ActivityStep.svelte';
	import Message from './Message.svelte';
	import type { Conversation } from '#lib/stores/conversations.svelte.js';
	import { collectionDisplayName } from '#lib/api/collection.js';
	import { transcriptBlocks, transcriptTurns } from '#lib/chat/activity.js';
	import type { Collection } from '#lib/types/documents.js';

	type Props = {
		collection: Collection;
		conversation: Conversation;
		providerReady: boolean;
		scrollElement?: HTMLElement;
	};

	let {
		collection,
		conversation,
		providerReady,
		scrollElement = $bindable(),
	}: Props = $props();

	const collectionName = $derived(collectionDisplayName(collection));
	const column = 'mx-auto w-full max-w-2xl px-3 sm:px-6';

	const transcript = $derived(conversation.items);
	const blocks = $derived(transcriptBlocks(transcript));
	const turns = $derived(transcriptTurns(blocks));
	const isGenerating = $derived(conversation.isGenerating);
	const showComposer = $derived(providerReady || isGenerating);

	let inputValue = $state('');

	const bottomSlack = 20;
	let initialScroll = true;

	function atBottom(element: HTMLElement): boolean {
		return (
			element.scrollTop + element.clientHeight >
			element.scrollHeight - bottomSlack
		);
	}

	// Follow new content only while the reader is at the end of the transcript.
	// `$effect.pre` runs before the DOM update, so the measurements below still
	// describe the view the reader is looking at — text, reasoning and tool-call
	// args all grow `text`, which is what re-runs the effect. Opening a
	// conversation always starts at its end.
	$effect.pre(() => {
		if (!transcript.at(-1)?.text) return;
		if (!initialScroll && scrollElement && !atBottom(scrollElement)) return;
		initialScroll = false;

		void tick().then(() => {
			if (scrollElement) {
				scrollElement.scrollTop = scrollElement.scrollHeight;
			}
		});
	});

	function handleSubmit(event: SubmitEvent) {
		event.preventDefault();
		if (isGenerating || !inputValue.trim()) return;
		const text = inputValue;
		inputValue = '';
		void conversation.sendMessage(text);
	}
</script>

{#snippet settingsLink()}
	<ButtonLink href={resolve('settings')} variant="solid">
		Open Settings
	</ButtonLink>
{/snippet}

<div class="flex h-full flex-col bg-neutral-50">
	<!-- Transcript -->
	<div
		bind:this={scrollElement}
		role="log"
		tabindex="-1"
		class="flex-1 overflow-y-auto"
	>
		<div class="{column} py-6">
			{#if transcript.length === 0 && !showComposer}
				<EmptyState
					title="Choose a language model to start researching"
					action={settingsLink}
				/>
			{:else if transcript.length === 0}
				<EmptyState title={`Ask questions about ${collectionName}`} />
			{:else}
				<div class="flex flex-col gap-8">
					<!-- One renderer over the transcript: blocks stay in place when a run
					     commits. A question is its own turn, so a reply's activity and text
					     sit closer to each other than to the question that prompted them. -->
					{#each turns as turn (turn.key)}
						<div class="flex flex-col gap-4">
							{#each turn.blocks as block (block.key)}
								{#if block.kind === 'activity'}
									<!-- Consecutive reasoning/tool steps read as one subordinate trail. -->
									<div class="flex flex-col gap-1">
										{#each block.steps as step (step.key)}
											<div data-activity-key={step.key}>
												<ActivityStepView {step} />
											</div>
										{/each}
									</div>
								{:else if block.item.kind === 'user_text'}
									<Message from="user" text={block.item.text} />
								{:else if block.item.kind === 'assistant_text'}
									<Message
										from="assistant"
										text={block.item.text}
										streaming={block.item.streaming}
										citations={block.item.answer_citations}
									/>
								{/if}
							{/each}
						</div>
					{/each}

					<!-- Placeholder for the gap between send and the first delta. -->
					{#if isGenerating && !transcript.some((item) => item.provisional)}
						<div role="status" class="text-sm text-neutral-600">Thinking…</div>
					{/if}
				</div>
			{/if}
		</div>
	</div>

	<!-- Error display -->
	{#if conversation.error}
		<div class="{column} pb-4">
			<Alert>{conversation.error}</Alert>
		</div>
	{/if}

	{#if showComposer}
		<!-- Composer -->
		<div class="{column} shrink-0 pb-6">
			<form class="flex items-center gap-2" onsubmit={handleSubmit}>
				<div class="min-w-0 flex-1">
					<Input
						label="Ask about your documents"
						hideLabel
						bind:value={inputValue}
						placeholder="Ask about your documents..."
						disabled={isGenerating}
					/>
				</div>
				{#if isGenerating}
					<Button
						variant="outline"
						disabled={!conversation.canCancel}
						onclick={() => conversation.cancelGeneration()}
					>
						Cancel
					</Button>
				{:else}
					<Button type="submit" variant="solid" disabled={!inputValue.trim()}>
						Send
					</Button>
				{/if}
			</form>
		</div>
	{:else if transcript.length > 0}
		<div
			class="{column} flex shrink-0 flex-wrap items-center justify-between gap-4 pb-6"
		>
			<p class="text-sm text-neutral-500">
				Choose a language model to continue this conversation.
			</p>
			{@render settingsLink()}
		</div>
	{/if}
</div>
