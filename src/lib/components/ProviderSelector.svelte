<script lang="ts">
	import { onDestroy, tick } from 'svelte';
	import { describeError } from '#lib/api/error.js';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Input from './Input.svelte';
	import Select from './Select.svelte';
	import {
		cancelProviderSignIn,
		configureProvider,
		modelProtocol,
		disableProvider,
		openSignInUrl,
		signInProvider,
		signOutProvider,
		type ProviderChoice,
		type ProviderSettings,
		type ProviderStatus,
		type SignInPrompt,
	} from '#lib/api/provider.js';

	interface Props {
		provider: ProviderStatus | null;
		providerError: string | null;
		providers: ProviderChoice[];
	}

	let { provider, providerError, providers }: Props = $props();
	let draft = $state(createDraft());
	let error = $state<string | null>(null);
	type Action = 'save' | 'disable' | 'sign-in' | 'sign-out';
	let pending = $state<Action | null>(null);
	let feedback = $state('');
	let prompt = $state<SignInPrompt | null>(null);
	let cancelling = $state(false);
	let lookup = $state<Promise<string> | null>(null);
	let lookupError = $state<string | null>(null);

	function createDraft(
		vendor = provider?.vendor,
		saved: ProviderStatus | null = provider,
	) {
		const choice = providers.find((p) => p.vendor === vendor);
		const model = saved?.model ?? choice?.models[0]?.id ?? '';
		const connection = choice?.signed_in === null ? saved : null;
		return {
			vendor: choice?.vendor ?? '',
			model,
			customModel: !choice?.models.some((m) => m.id === model),
			protocol: connection?.protocol ?? '',
			automatic: null as string | null,
			baseUrl: connection?.base_url ?? '',
			apiKey: '',
			keepApiKey: connection?.has_api_key ?? false,
		};
	}

	// Preview and save the same values, leaving the text being edited untouched.
	const settings = $derived<ProviderSettings>({
		vendor: draft.vendor,
		model: draft.model.trim(),
		protocol: draft.protocol || null,
		base_url: draft.baseUrl.trim() || null,
		api_key: draft.apiKey.trim() || null,
	});
	const choice = $derived(providers.find((p) => p.vendor === draft.vendor));
	const defaultProtocol = $derived(choice?.protocols[0]);
	const protocol = $derived(
		choice?.protocols.find(
			(p) => p.id === (settings.protocol ?? draft.automatic),
		) ?? defaultProtocol,
	);
	const needsEndpoint = $derived(protocol?.default_url === null);
	const needsKey = $derived(protocol?.requires_key ?? false);
	const canSave = $derived(
		!!choice &&
			!!settings.model &&
			!lookup &&
			!lookupError &&
			(choice.signed_in ??
				((!needsEndpoint || !!settings.base_url) &&
					(!needsKey || draft.keepApiKey || !!settings.api_key))),
	);

	// Both saved and newly entered keys belong to the selected destination.
	function edit(change: Partial<typeof draft>) {
		const previous = settings;
		const automatic = draft.automatic;
		Object.assign(draft, change);
		if (
			settings.vendor !== previous.vendor ||
			settings.base_url !== previous.base_url ||
			settings.protocol !== previous.protocol ||
			(automatic !== null && draft.automatic !== automatic)
		) {
			draft.apiKey = '';
			draft.keepApiKey = false;
		}
	}

	async function selectModel(change?: Partial<typeof draft>) {
		if (change) edit(change);
		lookup = null;
		lookupError = null;
		if (!choice || choice.protocols.length < 2 || settings.protocol) return;
		const { model } = settings;
		const known = choice.models.find((m) => m.id === model)?.protocol;
		if (known || !model)
			return edit({ automatic: known ?? defaultProtocol?.id });

		// Only Rig knows how to match custom names such as dated snapshots.
		const request = modelProtocol(choice.vendor, model);
		lookup = request;
		try {
			const automatic = await request;
			if (lookup === request) edit({ automatic });
		} catch (e) {
			if (lookup === request) lookupError = describeError(e);
		} finally {
			if (lookup === request) lookup = null;
		}
	}

	void selectModel();

	function clearMessages() {
		error = null;
		feedback = '';
	}

	async function update(action: Action) {
		if (pending) return;
		const trigger = document.activeElement;
		pending = action;
		clearMessages();
		try {
			if (action === 'save') {
				await configureProvider(
					settings,
					!settings.api_key && draft.keepApiKey,
				);
				feedback = 'Provider settings saved.';
			} else if (action === 'disable') {
				await disableProvider();
				feedback = 'Provider disabled.';
			} else if (action === 'sign-in') {
				await signInProvider(draft.vendor, (value) => (prompt = value));
			} else {
				await signOutProvider(draft.vendor);
			}
			if (action === 'save' || action === 'disable') {
				draft = createDraft();
				void selectModel();
			}
		} catch (e) {
			if (!cancelling) error = describeError(e);
		} finally {
			pending = null;
			prompt = null;
			cancelling = false;
		}
		// Disabling the fieldset blurs its controls. Don't interrupt someone who tabbed away.
		if (action !== 'sign-in' && error && trigger instanceof HTMLElement) {
			await tick();
			if (document.activeElement === document.body) trigger.focus();
		}
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (canSave) void update('save');
	}

	async function cancelSignIn() {
		cancelling = true;
		try {
			await cancelProviderSignIn();
		} catch (e) {
			error = describeError(e);
			cancelling = false;
		}
	}

	async function openBrowser(url: string) {
		try {
			await openSignInUrl(url);
		} catch (e) {
			error = describeError(e);
		}
	}

	onDestroy(() => {
		if (pending === 'sign-in' && !cancelling)
			void cancelProviderSignIn().catch(() => {});
	});
</script>

{#snippet endpoint()}
	<Input
		label="API endpoint"
		bind:value={() => draft.baseUrl, (baseUrl) => edit({ baseUrl })}
		required={needsEndpoint}
		placeholder={protocol?.default_url ?? undefined}
	/>
{/snippet}

{#snippet key()}
	<Input
		type="password"
		label="API key"
		bind:value={draft.apiKey}
		required={needsKey && !draft.keepApiKey}
		placeholder={draft.keepApiKey ? 'Saved API key' : undefined}
		hint={draft.keepApiKey
			? 'Leave blank to keep the saved key, or enter a new one to replace it.'
			: undefined}
	/>
	{#if draft.keepApiKey && !needsKey}
		<div>
			<Button
				variant="outline"
				size="sm"
				onclick={() => {
					draft.keepApiKey = false;
					clearMessages();
				}}
			>
				Remove saved key
			</Button>
		</div>
	{/if}
{/snippet}

<form class="flex flex-col gap-4" onsubmit={submit} oninput={clearMessages}>
	{#if providerError || provider?.error}
		<Alert>{providerError ?? provider?.error}</Alert>
	{/if}

	<fieldset class="flex min-w-0 flex-col gap-4" disabled={pending !== null}>
		<legend class="sr-only">Language model</legend>
		<Select
			label="Provider"
			value={draft.vendor}
			options={[
				{ value: '', label: 'Choose a provider' },
				...providers.map((p) => ({ value: p.vendor, label: p.vendor })),
			]}
			onchange={(vendor) => selectModel(createDraft(vendor, null))}
		/>

		{#if choice}
			{#if choice.signed_in !== null}
				<div class="flex flex-wrap items-center gap-3">
					{#if choice.signed_in}
						<p class="text-sm text-neutral-700">Signed in to {choice.vendor}</p>
						<Button variant="outline" onclick={() => update('sign-out')}>
							{pending === 'sign-out' ? 'Signing out…' : 'Sign out'}
						</Button>
					{:else}
						<Button variant="outline" onclick={() => update('sign-in')}>
							Sign in with {choice.vendor}
						</Button>
					{/if}
				</div>
			{/if}

			{#if choice.models.length > 0}
				<Select
					label="Model"
					value={draft.customModel ? '' : draft.model}
					options={[
						...choice.models.map((m) => ({ value: m.id, label: m.name })),
						{ value: '', label: 'Enter a model name…' },
					]}
					onchange={(model) => selectModel({ model, customModel: !model })}
				/>
			{/if}
			{#if draft.customModel}
				<Input
					label="Model name"
					required
					bind:value={() => draft.model, (model) => selectModel({ model })}
				/>
			{/if}

			{#if choice.signed_in === null}
				{#if needsEndpoint}{@render endpoint()}{/if}
				{#if needsKey}{@render key()}{/if}
				{#if choice.protocols.length > 1 || !needsEndpoint || !needsKey}
					{#key choice.vendor}
						<details
							open={provider?.vendor === choice.vendor &&
								!!(
									(provider.protocol && choice.protocols.length > 1) ||
									(provider.base_url && !needsEndpoint) ||
									(provider.has_api_key && !needsKey)
								)}
						>
							<summary
								class="cursor-pointer text-sm font-medium text-neutral-800"
							>
								Advanced settings
							</summary>
							<div class="mt-3 flex flex-col gap-4">
								{#if choice.protocols.length > 1}
									<Select
										label="API protocol"
										value={draft.protocol}
										options={[
											{ value: '', label: 'Automatic' },
											...choice.protocols.map((p) => ({
												value: p.id,
												label: p.id,
											})),
										]}
										onchange={(protocol) => selectModel({ protocol })}
									/>
								{/if}
								{#if !needsEndpoint}{@render endpoint()}{/if}
								{#if !needsKey}{@render key()}{/if}
							</div>
						</details>
					{/key}
				{/if}
			{/if}
		{/if}

		<div class="flex flex-wrap items-center gap-3">
			<Button type="submit" variant="solid" disabled={!canSave}>
				{pending === 'save' ? 'Saving…' : 'Save'}
			</Button>
			{#if provider}
				<Button variant="outline" onclick={() => update('disable')}>
					{pending === 'disable' ? 'Disabling…' : 'Disable'}
				</Button>
			{/if}
			<p role="status" class="text-sm text-neutral-600 empty:sr-only">
				{feedback}
			</p>
		</div>
	</fieldset>

	{#if pending === 'sign-in'}
		<div class="flex flex-col gap-3">
			<p role="status" class="text-sm text-neutral-700">
				{#if prompt?.code}
					Enter this code in your browser: <code class="font-semibold">
						{prompt.code}
					</code>
				{:else if prompt}
					Complete sign-in in your browser, then return to Insight.
				{:else}
					Starting sign-in…
				{/if}
			</p>
			<div class="flex flex-wrap items-center gap-3">
				{#if prompt}
					{@const url = prompt.url}
					<Button
						variant="outline"
						disabled={cancelling}
						onclick={() => openBrowser(url)}
					>
						Open browser
					</Button>
				{/if}
				<Button variant="outline" disabled={cancelling} onclick={cancelSignIn}>
					{cancelling ? 'Cancelling…' : 'Cancel sign-in'}
				</Button>
			</div>
		</div>
	{/if}

	{#if lookupError || error}
		<Alert>{lookupError ?? error}</Alert>
	{/if}
</form>
