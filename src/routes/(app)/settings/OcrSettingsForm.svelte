<script lang="ts">
	import { setOcrPreferences } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import OcrPreferenceFields from '#lib/components/OcrPreferenceFields.svelte';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';

	let { settings }: { settings: OcrSettings } = $props();
	let draft = $state<OcrPreferences | null>(null);
	let saving = $state(false);
	let saved = $state(false);
	let error = $state<string | null>(null);

	function edit(preferences: OcrPreferences) {
		draft = preferences;
		error = null;
		saved = false;
	}

	async function save() {
		if (saving || !draft) return;
		saving = true;
		error = null;
		try {
			await setOcrPreferences($state.snapshot(draft));
			draft = null;
			saved = true;
		} catch (e) {
			error = describeError(e);
		} finally {
			saving = false;
		}
	}
</script>

<div class="flex flex-col gap-4">
	<OcrPreferenceFields
		{settings}
		preferences={draft ?? settings.preferences}
		disabled={saving}
		onEdit={edit}
	/>
	<div class="flex flex-wrap items-center gap-3">
		<Button variant="solid" onclick={save} disabled={saving || !draft}>
			{saving ? 'Saving…' : 'Save OCR preferences'}
		</Button>
		<p role="status" class="text-sm text-neutral-600 empty:sr-only">
			{saved ? 'OCR preferences saved.' : ''}
		</p>
	</div>

	{#if error !== null}
		<Alert>Couldn’t save OCR preferences: {error}</Alert>
	{/if}
</div>
