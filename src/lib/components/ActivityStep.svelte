<script lang="ts">
	import CodeBlock from './CodeBlock.svelte';
	import Disclosure from './Disclosure.svelte';
	import Icon from './Icon.svelte';
	import LoadingSpinner from './LoadingSpinner.svelte';
	import EvidenceReferences from './EvidenceReferences.svelte';
	import { formatResult, type ActivityStep } from '#lib/chat/activity.js';

	type Props = { step: ActivityStep };

	let { step }: Props = $props();
</script>

{#if step.kind === 'reasoning'}
	<Disclosure>
		{#snippet summary()}
			{#if step.streaming || step.text.trim() === ''}
				<LoadingSpinner size="xs" ariaLabel="Thinking" />
			{/if}
			<span class="shrink-0 font-medium text-neutral-800">Thought</span>
			{#if !step.streaming && step.text.trim() !== ''}
				<span class="min-w-0 truncate text-neutral-400">{step.preview}</span>
			{/if}
		{/snippet}
		<div class="text-sm leading-relaxed text-neutral-700">
			<pre class="break-words whitespace-pre-wrap">{step.text}</pre>
		</div>
	</Disclosure>
{:else}
	<Disclosure open={step.isError}>
		{#snippet summary()}
			{#if step.executing}
				<LoadingSpinner size="xs" ariaLabel="Running" />
			{:else if step.isError}
				<Icon name="warning" size="xs" label="Failed" />
			{:else}
				<Icon name="check" size="xs" label="Finished" />
			{/if}
			<span class="min-w-0 truncate">{step.label}</span>
			{#if step.hint}
				<span class="ms-auto shrink-0 ps-2 text-neutral-400">{step.hint}</span>
			{/if}
		{/snippet}

		<div class="flex flex-col gap-2">
			{#if step.argsLines.length > 0}
				<dl class="flex flex-col gap-1 font-mono text-xs leading-relaxed">
					{#each step.argsLines as line (line.key)}
						<div class="flex gap-2">
							<dt class="shrink-0 text-neutral-400">{line.key}:</dt>
							<dd
								class="min-w-0 break-words whitespace-pre-wrap text-neutral-700"
							>
								{line.value}
							</dd>
						</div>
					{/each}
				</dl>
				{#if step.argsTruncated}
					<CodeBlock text={step.argsText} />
				{/if}
			{:else if !step.argsParseable && step.argsText.trim()}
				<CodeBlock text={step.argsText} />
			{/if}

			{#if step.resultText !== null}
				{#if step.evidence.length > 0 && !step.isError}
					<!-- The tool's cited passages, as the backend typed them. A result
					     without references has no listed passages to open. -->
					<EvidenceReferences evidence={step.evidence} />
				{:else}
					<CodeBlock text={formatResult(step.resultText)} />
				{/if}
			{/if}
		</div>
	</Disclosure>
{/if}
