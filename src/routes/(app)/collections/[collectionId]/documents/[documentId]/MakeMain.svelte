<script lang="ts">
	import { selectExtraction } from '#lib/api/document.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';

	interface Props {
		collectionId: string;
		documentId: string;
		revision: string;
	}

	let { collectionId, documentId, revision }: Props = $props();
	let selecting = $state(false);
	let selectError = $state<string | null>(null);

	async function makeMain() {
		selecting = true;
		selectError = null;
		try {
			await selectExtraction(collectionId, documentId, revision);
		} catch (error) {
			selectError = `Failed to make extraction main: ${describeError(error)}`;
		} finally {
			selecting = false;
		}
	}
</script>

<Button variant="outline" size="sm" disabled={selecting} onclick={makeMain}>
	{selecting ? 'Making main…' : 'Make main'}
</Button>
{#if selectError}<Alert>{selectError}</Alert>{/if}
