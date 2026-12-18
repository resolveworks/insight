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
		description="Documents are stored locally. Research sends your conversation and relevant document content to your selected provider."
	>
		<ProviderSelector
			provider={data.provider}
			providerError={data.providerError}
		/>
	</CardSection>
	<section id="ocr" class="scroll-mt-6">
		<CardSection
			title="Optical Character Recognition (OCR)"
			description="Choose how Insight reads scanned documents. OCR runs on your device and downloads any required files on first use."
		>
			{#if data.ocr}
				<OcrSettingsForm settings={data.ocr} />
			{:else}
				<Alert>Couldn’t load OCR preferences: {data.ocrError}</Alert>
			{/if}
		</CardSection>
	</section>
</Page>
