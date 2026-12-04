<script lang="ts">
	import { setOcrPreferences } from '#lib/api/ocr.js';
	import { describeError } from '#lib/api/provider.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import Field from '#lib/components/Field.svelte';
	import Select from '#lib/components/Select.svelte';
	import {
		ocrEngineLabels,
		ocrLanguageLabel,
		ocrPaddleModelLabels,
		ocrTessdataLabels,
	} from '#lib/ocr-labels.js';
	import type { OcrPreferences, OcrSettings } from '#lib/types/ocr.js';

	let { settings }: { settings: OcrSettings } = $props();
	let draft = $state<OcrPreferences | null>(null);
	let saving = $state(false);
	let saved = $state(false);
	let error = $state<string | null>(null);

	const preferences = $derived(draft ?? settings.preferences);
	const automatic = $derived(preferences.engine === 'automatic');
	const paddleOnly = $derived(preferences.engine === 'paddleocr');
	const languageOptions = $derived(
		(paddleOnly ? settings.paddle_languages : settings.tesseract_languages)
			.map((value) => ({ value, label: ocrLanguageLabel(value) }))
			.sort((a, b) => a.label.localeCompare(b.label)),
	);
	const addableLanguages = $derived(
		languageOptions.filter(
			({ value }) => !preferences.languages.includes(value),
		),
	);

	function options(labels: Record<string, string>) {
		return Object.entries(labels).map(([value, label]) => ({ value, label }));
	}

	function edit(update: Partial<OcrPreferences>) {
		draft = { ...preferences, ...update };
		error = null;
		saved = false;
	}

	function selectEngine(engine: OcrPreferences['engine']) {
		const catalog =
			engine === 'paddleocr'
				? settings.paddle_languages
				: settings.tesseract_languages;
		const languages = preferences.languages.filter((id) =>
			catalog.includes(id),
		);
		edit({
			engine,
			languages: engine === 'paddleocr' ? languages.slice(0, 1) : languages,
		});
	}

	function addLanguage(event: Event & { currentTarget: HTMLSelectElement }) {
		const select = event.currentTarget;
		if (select.value)
			edit({ languages: [...preferences.languages, select.value] });
		select.value = '';
	}

	function moveLanguageUp(index: number) {
		const languages = [...preferences.languages];
		[languages[index - 1], languages[index]] = [
			languages[index],
			languages[index - 1],
		];
		edit({ languages });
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

<fieldset disabled={saving} class="flex flex-col gap-4">
	<legend class="sr-only">OCR preferences</legend>
	<Select
		id="ocr-engine"
		label="OCR engine"
		value={preferences.engine}
		options={options(ocrEngineLabels)}
		onchange={(value) => selectEngine(value as OcrPreferences['engine'])}
	/>
	{#if automatic}
		<p class="text-sm text-neutral-500">
			Xberg uses Tesseract with PaddleOCR as a fallback.
		</p>
	{/if}

	{#if paddleOnly}
		<Select
			id="ocr-language"
			label="OCR language"
			value={preferences.languages[0] ?? ''}
			options={[{ value: '', label: 'Default (English)' }, ...languageOptions]}
			onchange={(value) => edit({ languages: value ? [value] : [] })}
		/>
	{:else}
		<div class="flex flex-col gap-2">
			<Field id="ocr-add-language" label="Add an OCR language">
				<select
					id="ocr-add-language"
					class="w-full cursor-pointer field"
					onchange={addLanguage}
					disabled={addableLanguages.length === 0}
				>
					<option value="">
						{addableLanguages.length === 0
							? 'No more languages to add'
							: 'Choose a language…'}
					</option>
					{#each addableLanguages as { value, label } (value)}
						<option {value}>{label}</option>
					{/each}
				</select>
			</Field>
			{#if preferences.languages.length}
				<ol
					aria-label="Selected OCR languages"
					class="list-decimal space-y-1 pl-6 text-sm"
				>
					{#each preferences.languages as id, index (id)}
						{@const label = ocrLanguageLabel(id)}
						<li>
							<div class="flex flex-wrap items-center justify-between gap-x-2">
								<span>{label}</span>
								<div class="flex gap-1">
									{#if index > 0}
										<Button
											variant="ghost"
											size="sm"
											label={`Move ${label} up`}
											onclick={() => moveLanguageUp(index)}
										>
											Move up
										</Button>
									{/if}
									<Button
										variant="ghost"
										size="sm"
										label={`Remove ${label}`}
										onclick={() =>
											edit({
												languages: preferences.languages.filter(
													(language) => language !== id,
												),
											})}
									>
										Remove
									</Button>
								</div>
							</div>
						</li>
					{/each}
				</ol>
			{/if}
		</div>
	{/if}
	<p class="text-sm text-neutral-500">
		If you don’t select a language, Xberg defaults to English. Languages are not
		detected automatically.
		{#if !paddleOnly}
			The first language is normally the primary one.
		{/if}
		{#if automatic}
			Xberg uses the ordered list to choose the PaddleOCR fallback language.
			Insight doesn’t override that choice.
		{/if}
	</p>

	{#if !paddleOnly}
		<Select
			id="ocr-tessdata"
			label="Tesseract language packs"
			value={preferences.tessdata ?? 'default'}
			options={options(ocrTessdataLabels)}
			onchange={(value) =>
				edit({
					tessdata:
						value === 'default' ? null : (value as OcrPreferences['tessdata']),
				})}
		/>
	{/if}
	{#if preferences.engine !== 'tesseract'}
		<Select
			id="ocr-paddle-model"
			label={automatic ? 'PaddleOCR fallback model' : 'PaddleOCR model'}
			hint="PP-OCRv6 Tiny supports fewer languages. Default lets Xberg choose the model."
			value={preferences.paddle_model ?? 'default'}
			options={options(ocrPaddleModelLabels)}
			onchange={(value) =>
				edit({
					paddle_model:
						value === 'default'
							? null
							: (value as OcrPreferences['paddle_model']),
				})}
		/>
	{/if}

	<div class="flex flex-wrap items-center gap-3">
		<Button variant="solid" onclick={save} disabled={!draft}>
			{saving ? 'Saving…' : 'Save OCR preferences'}
		</Button>
		<p role="status" class="text-sm text-neutral-600">
			{saved ? 'OCR preferences saved.' : ''}
		</p>
	</div>

	{#if error !== null}
		<Alert>Couldn’t save OCR preferences: {error}</Alert>
	{/if}
</fieldset>
