<script lang="ts">
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';

	type State =
		| { status: 'loading' }
		| { status: 'ready'; invitation: string }
		| { status: 'error'; message: string };

	interface Props {
		state: State;
		copied: boolean;
		copyError: string | null;
		onCopy: () => void;
	}

	let { state, copied, copyError, onCopy }: Props = $props();
</script>

{#if state.status === 'ready'}
	<div class="flex flex-col gap-3">
		<div class="flex items-start gap-2">
			<code class="flex-1 font-mono text-xs break-all text-neutral-500">
				{state.invitation}
			</code>
			<Button size="sm" variant="outline" onclick={onCopy}>
				{copied ? 'Copied!' : 'Copy'}
			</Button>
		</div>
		<p class="text-xs text-neutral-600">
			Anyone with this invitation can view and change all documents, including
			those in Trash. Access cannot be revoked.
		</p>
		{#if copyError}
			<Alert>{copyError}</Alert>
		{/if}
		<p class="text-xs text-neutral-500">
			Both of you must be online for the first sync.
		</p>
	</div>
{:else if state.status === 'error'}
	<Alert>{state.message}</Alert>
{:else}
	<p role="status" class="text-sm text-neutral-600">Creating invitation…</p>
{/if}
