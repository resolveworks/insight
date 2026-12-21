<script lang="ts">
	import { onDestroy, tick } from 'svelte';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Input from './Input.svelte';
	import Select from './Select.svelte';
	import {
		cancelProviderSignIn,
		configureProvider,
		describeError,
		disableProvider,
		openSignInUrl,
		signInProvider,
		signOutProvider,
		type ProviderChoice,
		type ProviderStatus,
		type SignInPrompt,
	} from '#lib/api/provider.js';

	interface Props {
		provider: ProviderStatus | null;
		providerError: string | null;
		providers: ProviderChoice[];
	}

	interface Draft {
		vendor: string;
		model: string;
		customModel: boolean;
		protocol: string;
		baseUrl: string;
		apiKey: string;
		keepApiKey: boolean;
	}

	let { provider, providerError, providers }: Props = $props();
	let edits = $state<Draft | null>(null);
	let error = $state<string | null>(null);
	let pending = $state<'save' | 'disable' | 'sign-in' | 'sign-out' | null>(
		null,
	);
	let feedback = $state('');
	let prompt = $state<SignInPrompt | null>(null);
	let cancelling = $state(false);
	let signInTask: Promise<void> | null = null;

	const savedChoice = $derived(
		providers.find((p) => p.vendor === provider?.vendor),
	);
	const draft = $derived(
		edits ?? {
			vendor: savedChoice?.vendor ?? '',
			model: provider?.model ?? '',
			customModel: !savedChoice?.models.some((m) => m.id === provider?.model),
			protocol: provider?.protocol ?? '',
			baseUrl: provider?.base_url ?? '',
			apiKey: '',
			keepApiKey: provider?.has_api_key ?? false,
		},
	);
	const choice = $derived(providers.find((p) => p.vendor === draft.vendor));
	const protocol = $derived(choice && resolveProtocol(choice, draft));
	const needsEndpoint = $derived(protocol?.default_url === null);
	const needsKey = $derived(protocol?.requires_key ?? false);
	const canSave = $derived(
		!!choice &&
			!!draft.model.trim() &&
			(choice.sign_in
				? choice.signed_in
				: (!needsEndpoint || !!draft.baseUrl.trim()) &&
					(!needsKey || draft.keepApiKey || !!draft.apiKey.trim())),
	);

	function resolveProtocol(choice: ProviderChoice, draft: Draft) {
		const id =
			draft.protocol ||
			choice.models.find((m) => m.id === draft.model.trim())?.protocol;
		return choice.protocols.find((p) => p.id === id) ?? choice.protocols[0];
	}

	function selectVendor(vendor: string) {
		const model =
			providers.find((p) => p.vendor === vendor)?.models[0]?.id ?? '';
		edits = {
			vendor,
			model,
			customModel: !model,
			protocol: '',
			baseUrl: '',
			apiKey: '',
			keepApiKey: false,
		};
		error = null;
		feedback = '';
	}

	function edit(change: Partial<Draft>) {
		const next = { ...draft, ...change };
		// A key belongs to the protocol and endpoint it was entered for.
		if (
			next.baseUrl.trim() !== draft.baseUrl.trim() ||
			next.protocol !== draft.protocol ||
			(choice && resolveProtocol(choice, next)?.id !== protocol?.id)
		) {
			next.apiKey = '';
			next.keepApiKey = false;
		}
		edits = next;
		error = null;
		feedback = '';
	}

	async function update(action: 'save' | 'disable' | 'sign-out') {
		if (pending || cancelling) return;
		const trigger = document.activeElement;
		pending = action;
		feedback = '';
		error = null;
		try {
			if (action === 'save') {
				const apiKey = choice?.sign_in ? null : draft.apiKey.trim() || null;
				await configureProvider({
					vendor: draft.vendor,
					model: draft.model.trim(),
					protocol: choice?.sign_in ? null : draft.protocol || null,
					baseUrl: choice?.sign_in ? null : draft.baseUrl.trim() || null,
					apiKey,
					keepApiKey: !choice?.sign_in && !apiKey && draft.keepApiKey,
				});
				feedback = 'Provider settings saved.';
			} else if (action === 'disable') {
				await disableProvider();
				feedback = 'Provider disabled.';
			} else {
				await signOutProvider(draft.vendor);
			}
			if (action !== 'sign-out') edits = null;
		} catch (e) {
			error = describeError(e);
		} finally {
			pending = null;
		}
		// Disabling the fieldset blurs its controls. Don't interrupt someone who tabbed away.
		if (error && trigger instanceof HTMLElement) {
			await tick();
			if (document.activeElement === document.body) trigger.focus();
		}
	}

	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (canSave) void update('save');
	}

	async function signIn() {
		if (pending || cancelling) return;
		pending = 'sign-in';
		error = null;
		feedback = '';
		signInTask = signInProvider(draft.vendor, (value) => (prompt = value));
		try {
			await signInTask;
		} catch (e) {
			if (!cancelling) error = describeError(e);
		} finally {
			prompt = null;
			pending = null;
			signInTask = null;
		}
	}

	async function cancelSignIn() {
		if (cancelling) return;
		cancelling = true;
		try {
			await cancelProviderSignIn();
			await signInTask?.catch(() => {});
		} catch (e) {
			error = describeError(e);
		} finally {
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
		type="url"
		label="API endpoint"
		value={draft.baseUrl}
		oninput={(baseUrl) => edit({ baseUrl })}
		required={needsEndpoint}
		placeholder={protocol?.default_url ?? 'https://api.example.com/v1'}
		hint={needsEndpoint
			? undefined
			: 'Leave blank to use the default endpoint.'}
	/>
{/snippet}

{#snippet key()}
	<Input
		type="password"
		label="API key"
		value={draft.apiKey}
		oninput={(apiKey) => edit({ apiKey })}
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
				onclick={() => edit({ keepApiKey: false })}
			>
				Remove saved key
			</Button>
		</div>
	{/if}
{/snippet}

<form class="flex flex-col gap-4" onsubmit={submit}>
	{#if providerError || provider?.error}
		<Alert>{providerError ?? provider?.error}</Alert>
	{/if}

	<fieldset
		class="flex min-w-0 flex-col gap-4"
		disabled={pending !== null || cancelling}
	>
		<legend class="sr-only">Language model</legend>
		<Select
			label="Provider"
			value={draft.vendor}
			options={[
				{ value: '', label: 'Choose a provider' },
				...providers.map((p) => ({ value: p.vendor, label: p.name })),
			]}
			onchange={selectVendor}
		/>

		{#if choice}
			{#if choice.sign_in}
				<div class="flex flex-wrap items-center gap-3">
					{#if choice.signed_in}
						<p class="text-sm text-neutral-700">Signed in to {choice.name}</p>
						<Button variant="outline" onclick={() => update('sign-out')}>
							{pending === 'sign-out' ? 'Signing out…' : 'Sign out'}
						</Button>
					{:else}
						<Button variant="outline" onclick={signIn}>
							Sign in with {choice.name}
						</Button>
					{/if}
				</div>
			{/if}

			{#if choice.models.length > 0}
				<Select
					label="Model"
					hint="Suggestions only. Choose a model available on your account or device."
					value={draft.customModel ? '' : draft.model}
					options={[
						...choice.models.map((m) => ({ value: m.id, label: m.name })),
						{ value: '', label: 'Enter a model name…' },
					]}
					onchange={(model) => edit({ model, customModel: !model })}
				/>
			{/if}
			{#if draft.customModel}
				<Input
					label="Model name"
					required
					value={draft.model}
					oninput={(model) => edit({ model })}
				/>
			{/if}

			{#if !choice.sign_in}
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
												label: p.name,
											})),
										]}
										onchange={(protocol) => edit({ protocol })}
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

	{#if error}
		<Alert>{error}</Alert>
	{/if}
</form>
