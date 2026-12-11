<script lang="ts">
	import { resolve } from '$app/paths';
	import { describeError } from '#lib/api/provider.js';
	import { rebuildSearchIndex } from '#lib/api/search.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import CardSection from '#lib/components/CardSection.svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import ProviderSelector from '#lib/components/ProviderSelector.svelte';
	import OcrSettingsForm from './OcrSettingsForm.svelte';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();
	let rebuild = $state<
		| { status: 'idle' | 'running' | 'done' }
		| { status: 'failed'; message: string }
	>({ status: 'idle' });

	async function rebuildIndex() {
		rebuild = { status: 'running' };
		try {
			await rebuildSearchIndex();
			rebuild = { status: 'done' };
		} catch (error) {
			rebuild = { status: 'failed', message: describeError(error) };
		}
	}
</script>

<Page measure="prose">
	{#snippet header()}
		<PageHeader
			title="Settings"
			back={{ href: resolve('collections'), label: 'Back to collections' }}
		/>
	{/snippet}
	<CardSection
		title="Language Model"
		description="Choose a chat provider from the registry. Only the conversation is sent to the provider — documents never leave your machine."
	>
		<ProviderSelector
			provider={data.provider}
			providerError={data.providerError}
		/>
	</CardSection>
	<CardSection
		title="Optical Character Recognition (OCR)"
		description="Choose how Insight reads text from scans in future extractions. OCR runs on your device. Xberg downloads any needed files on first use."
	>
		{#if data.ocr}
			<OcrSettingsForm settings={data.ocr} />
		{:else}
			<Alert>Couldn’t load OCR preferences: {data.ocrError}</Alert>
		{/if}
	</CardSection>
	<CardSection
		title="Search index"
		description="Rebuild search for all collections on this device using extractions already stored here. Your documents and extractions won’t change. Search results may be incomplete while the index rebuilds."
	>
		<div class="flex flex-col gap-3">
			<div class="flex flex-wrap items-center gap-3">
				<Button
					variant="outline"
					onclick={rebuildIndex}
					disabled={rebuild.status === 'running'}
				>
					{rebuild.status === 'running'
						? 'Rebuilding…'
						: 'Rebuild search index'}
				</Button>
				<p role="status" class="text-sm text-neutral-600">
					{rebuild.status === 'done' ? 'Search index rebuilt.' : ''}
				</p>
			</div>
			{#if rebuild.status === 'failed'}
				<Alert>Couldn’t rebuild the search index: {rebuild.message}</Alert>
			{/if}
		</div>
	</CardSection>
</Page>
