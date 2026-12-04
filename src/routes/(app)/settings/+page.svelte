<script lang="ts">
	import { resolve } from '$app/paths';
	import Alert from '#lib/components/Alert.svelte';
	import CardSection from '#lib/components/CardSection.svelte';
	import Page from '#lib/components/Page.svelte';
	import PageHeader from '#lib/components/PageHeader.svelte';
	import ProviderSelector from '#lib/components/ProviderSelector.svelte';
	import OcrSettingsForm from './OcrSettingsForm.svelte';
	import type { PageProps } from './$types';

	let { data }: PageProps = $props();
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
</Page>
