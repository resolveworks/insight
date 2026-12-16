<script lang="ts">
	import { onMount, tick } from 'svelte';
	import Button from './Button.svelte';
	import Input from './Input.svelte';
	import Select from './Select.svelte';
	import Alert from './Alert.svelte';
	import {
		configureProvider,
		describeError,
		disableProvider,
		listModels,
		listProviders,
		type ModelChoice,
		type ProviderConfig,
	} from '#lib/api/provider.js';

	interface Props {
		provider: ProviderConfig | null;
		providerError: string | null;
	}

	let { provider, providerError }: Props = $props();

	const current = $derived(provider?.current);

	let selections = $state<string[]>([]);
	let family = $state('');
	let model = $state('');
	let apiKey = $state('');
	let baseUrl = $state('');
	let models = $state<ModelChoice[]>([]);
	let error = $state<string | null>(null);
	let pending = $state<'save' | 'disable' | null>(null);
	let feedback = $state('');

	const canSave = $derived(!!family && !!model.trim());
	const providerOptions = $derived(
		selections.map((id) => ({ value: id, label: id })),
	);
	const modelOptions = $derived(
		model && !models.some((m) => m.id === model)
			? [
					{ value: model, label: model },
					...models.map((m) => ({ value: m.id, label: m.name })),
				]
			: models.map((m) => ({ value: m.id, label: m.name })),
	);

	async function selectFamily(id: string) {
		family = id;
		model = '';
		error = null;
		let listed: ModelChoice[] = [];
		try {
			listed = await listModels(id);
		} catch (e) {
			error = describeError(e);
		}
		models = listed;
		model = listed[0]?.id ?? '';
	}

	async function update(action: 'save' | 'disable') {
		const trigger = document.activeElement;
		pending = action;
		feedback = '';
		error = null;
		try {
			if (action === 'save') {
				await configureProvider({
					family,
					apiKey: apiKey.trim() || null,
					baseUrl: baseUrl.trim() || null,
					model: model.trim(),
				});
				feedback = 'Provider settings saved.';
			} else {
				await disableProvider();
				feedback = 'Provider disabled.';
			}
		} catch (e) {
			error = describeError(e);
		} finally {
			pending = null;
		}
		// Disabling the fieldset blurs the button. Don't interrupt someone who tabbed away.
		if (error && trigger instanceof HTMLButtonElement) {
			await tick();
			if (document.activeElement === document.body) trigger.focus();
		}
	}

	onMount(async () => {
		try {
			selections = await listProviders();
		} catch (e) {
			error = describeError(e);
		}
		const configured = current;
		if (configured) {
			family = configured.family;
			model = configured.model;
			apiKey = configured.api_key ?? '';
			baseUrl = configured.base_url ?? '';
			try {
				models = await listModels(configured.family);
			} catch (e) {
				error = describeError(e);
			}
		} else if (selections.length > 0) {
			await selectFamily(selections[0]);
		}
	});
</script>

<fieldset
	class="flex min-w-0 flex-col gap-4"
	disabled={pending !== null}
	oninput={() => (feedback = '')}
>
	<legend class="sr-only">Language model</legend>
	{#if providerError}
		<Alert>{providerError}</Alert>
	{:else if provider?.status.error}
		<Alert>{provider.status.error}</Alert>
	{/if}

	<Select
		label="Provider"
		value={family}
		options={providerOptions}
		onchange={selectFamily}
	/>

	<Input
		type="text"
		label="Base URL"
		bind:value={baseUrl}
		placeholder="https://api.example.com/v1"
	/>

	<Input
		type="password"
		label="API Key"
		bind:value={apiKey}
		placeholder="API key"
	/>

	<Select
		label="Model"
		value={model}
		onchange={(value) => (model = value)}
		options={modelOptions}
	/>

	<div class="flex flex-wrap items-center gap-3">
		<Button variant="solid" onclick={() => update('save')} disabled={!canSave}>
			{pending === 'save' ? 'Saving…' : 'Save'}
		</Button>
		{#if current}
			<Button variant="outline" onclick={() => update('disable')}>
				{pending === 'disable' ? 'Disabling…' : 'Disable'}
			</Button>
		{/if}
		<p role="status" class="text-sm text-neutral-600 empty:sr-only">
			{feedback}
		</p>
	</div>

	{#if error}
		<Alert>{error}</Alert>
	{/if}
</fieldset>
