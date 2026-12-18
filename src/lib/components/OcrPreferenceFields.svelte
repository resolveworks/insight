<script lang="ts">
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

	interface Props {
		settings: OcrSettings;
		preferences: OcrPreferences;
		disabled?: boolean;
		onEdit: (preferences: OcrPreferences) => void;
	}

	let { settings, preferences, disabled = false, onEdit }: Props = $props();

	const orientationHintId = $props.id();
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
		onEdit({ ...preferences, ...update });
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
</script>

<fieldset {disabled} class="flex flex-col gap-4">
	<legend class="sr-only">OCR preferences</legend>
	<Select
		label="OCR engine"
		hint={automatic
			? 'Xberg uses Tesseract with PaddleOCR as a fallback.'
			: undefined}
		value={preferences.engine}
		options={options(ocrEngineLabels)}
		onchange={(value) => selectEngine(value as OcrPreferences['engine'])}
	/>

	{#if paddleOnly}
		<Select
			label="OCR language"
			value={preferences.languages[0] ?? ''}
			options={[{ value: '', label: 'Default (English)' }, ...languageOptions]}
			onchange={(value) => edit({ languages: value ? [value] : [] })}
		/>
	{:else}
		<div class="flex flex-col gap-2">
			<Field label="Add an OCR language">
				{#snippet children(field)}
					<select
						{...field}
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
				{/snippet}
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
											variant="outline"
											size="sm"
											label={`Move ${label} up`}
											onclick={() => moveLanguageUp(index)}
										>
											Move up
										</Button>
									{/if}
									<Button
										variant="outline"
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

	<div class="flex flex-col gap-1">
		<label class="flex items-center gap-2 text-sm font-medium text-neutral-800">
			<input
				type="checkbox"
				class="size-4 shrink-0 accent-neutral-800 focus-visible:focus-ring"
				aria-describedby={orientationHintId}
				checked={preferences.detect_page_orientation}
				onchange={(event) =>
					edit({ detect_page_orientation: event.currentTarget.checked })}
			/>
			Detect page orientation
		</label>
		<p id={orientationHintId} class="pl-6 text-xs text-neutral-600">
			Correct sideways or upside-down pages before OCR without changing the
			original.
		</p>
	</div>
</fieldset>
