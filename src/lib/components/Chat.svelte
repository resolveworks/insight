<script lang="ts">
	import type { ProviderStatus } from '#lib/api/provider.js';
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import Button from './Button.svelte';
	import ButtonLink from './ButtonLink.svelte';
	import Icon from './Icon.svelte';
	import Textarea from './Textarea.svelte';
	import Alert from './Alert.svelte';
	import EmptyState from './EmptyState.svelte';
	import ActivityStepView from './ActivityStep.svelte';
	import Message from './Message.svelte';
	import type { Conversation } from '#lib/stores/conversations.svelte.js';
	import {
		isCatalogComplete,
		pipelineProgressFor,
	} from '#lib/pipeline.svelte.js';
	import { projectTranscript } from '#lib/chat/activity.js';
	import type { Collection } from '#lib/types/files.js';

	type Props = {
		collection: Collection;
		conversation: Conversation;
		provider: ProviderStatus | null;
		scrollElement?: HTMLElement;
		composer?: HTMLTextAreaElement;
	};

	let {
		collection,
		conversation,
		provider,
		scrollElement = $bindable(),
		composer = $bindable(),
	}: Props = $props();

	const column = 'mx-auto w-full max-w-2xl px-3 sm:px-6';

	const history = $derived(projectTranscript(conversation.history));
	const live = $derived(projectTranscript(conversation.live, history.names));
	// Keep one keyed list so open disclosures survive the handoff to history.
	const turns = $derived([...history.turns, ...live.turns]);
	const isGenerating = $derived(conversation.isGenerating);
	const starting = $derived(conversation.history.length === 0 && !isGenerating);

	const progress = $derived(pipelineProgressFor(collection.id));
	const emptyCollection = $derived(
		collection.file_count === 0 &&
			!progress?.import?.active &&
			isCatalogComplete(progress?.search),
	);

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
	// describe the view the reader is looking at.
	$effect.pre(() => {
		if (!turns.length) return;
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
		composer?.focus();
		void conversation.sendMessage(conversation.draft);
	}
</script>

{#snippet settingsLink()}
	<ButtonLink href={resolve('settings')} variant="solid">
		Open Settings
	</ButtonLink>
{/snippet}

<div class="flex h-full flex-col overflow-y-auto bg-neutral-50">
	<!-- Transcript -->
	<div
		bind:this={scrollElement}
		role="log"
		tabindex="-1"
		class={starting ? 'h-0' : 'flex-1 overflow-y-auto'}
	>
		{#if !starting}
			<div class="{column} pt-6 pb-3">
				<div class="flex flex-col gap-6">
					<!-- Leave more room before a new question than between it and its reply. -->
					{#each turns as turn, i (turn.key)}
						{@const first = turn.blocks[0]}
						<div
							class="flex flex-col gap-5"
							class:mt-4={i > 0 &&
								first.kind === 'item' &&
								first.item.kind === 'user_text'}
						>
							{#each turn.blocks as block (block.key)}
								{#if block.kind === 'activity'}
									<!-- Consecutive reasoning/tool steps read as one subordinate trail. -->
									<div class="flex flex-col">
										{#each block.steps as step (step.key)}
											<div
												data-activity-key={step.key}
												class={step.kind === 'reasoning'
													? 'my-2 first:mt-0 last:mb-0 empty:my-0'
													: ''}
											>
												<ActivityStepView {step} />
											</div>
										{/each}
									</div>
								{:else}
									{@const item = block.item}
									{#if item.kind === 'user_text'}
										<Message from="user" text={item.text} />
									{:else if item.kind === 'assistant_text'}
										<Message
											from="assistant"
											text={item.text}
											streaming={item.streaming}
											citations={item.answer_citations}
											citationOffset={block.citationOffset}
										/>
									{/if}
								{/if}
							{/each}
						</div>
					{/each}

					<!-- Placeholder for the gap between send and the first delta. -->
					{#if isGenerating && conversation.live.length === 0}
						<div role="status" class="text-sm text-neutral-600">Thinking…</div>
					{/if}
				</div>
			</div>
		{/if}
	</div>

	<div class="{column} shrink-0 {starting ? 'my-auto' : 'pt-3 pb-6'}">
		{#if conversation.error}
			<div class="mb-4 whitespace-pre-line">
				<Alert>{conversation.error}</Alert>
			</div>
		{/if}
		{#if starting && emptyCollection}
			<EmptyState
				title={collection.name === null
					? 'Waiting for collection data'
					: 'Add files to start researching'}
			>
				{#snippet action()}
					<ButtonLink
						href={resolve(`collections/${collection.id}/files`)}
						variant="solid"
					>
						Open Files
					</ButtonLink>
				{/snippet}
			</EmptyState>
		{:else if provider?.error === null || isGenerating}
			<form onsubmit={handleSubmit}>
				<Textarea
					label="Ask about your files"
					hideLabel
					bind:element={composer}
					bind:value={conversation.draft}
					rows={1}
					autoGrow
					placeholder="Ask about your files…"
					readonly={isGenerating}
					onkeydown={(event) => {
						if (
							event.key !== 'Enter' ||
							event.shiftKey ||
							event.isComposing ||
							event.keyCode === 229
						)
							return;
						event.preventDefault();
						event.currentTarget.form!.requestSubmit();
					}}
				>
					{#snippet action()}
						{#if isGenerating}
							<Button
								variant="ghost"
								size="icon"
								label="Stop"
								disabled={!conversation.canCancel}
								onclick={() => {
									composer?.focus();
									void conversation.cancelGeneration();
								}}
							>
								<Icon name="stop" size="md" />
							</Button>
						{:else}
							<Button
								type="submit"
								variant="ghost"
								size="icon"
								label="Send"
								disabled={!conversation.draft.trim()}
							>
								<Icon name="arrow-up" size="md" />
							</Button>
						{/if}
					{/snippet}
				</Textarea>
			</form>
			{#if !isGenerating && provider}
				<p class="mt-2 text-center text-xs wrap-anywhere text-neutral-600">
					<a
						class="font-medium underline underline-offset-2"
						href={resolve('settings')}
					>
						{provider.name} · {provider.model}
					</a>
					<br />
					Conversation history and retrieved evidence go to {provider.destination ??
						provider.name}.
				</p>
			{/if}
		{:else if starting}
			<EmptyState
				title={provider?.error ??
					'Choose a language model to start researching'}
				action={settingsLink}
			/>
		{:else}
			<div class="flex flex-wrap items-center justify-between gap-4">
				<p class="text-sm text-neutral-500">
					{provider?.error ??
						'Choose a language model to continue this conversation.'}
				</p>
				{@render settingsLink()}
			</div>
		{/if}
	</div>
</div>
