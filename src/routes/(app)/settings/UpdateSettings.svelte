<script lang="ts">
	import { describeError } from '#lib/api/provider.js';
	import {
		checkForUpdate,
		installUpdate,
		setAutomaticUpdateChecks,
		type UpdateProgress,
		type UpdateStatus,
	} from '#lib/api/updates.js';
	import Alert from '#lib/components/Alert.svelte';
	import Button from '#lib/components/Button.svelte';
	import CardSection from '#lib/components/CardSection.svelte';
	import Modal from '#lib/components/Modal.svelte';

	let { status }: { status: UpdateStatus } = $props();
	let saving = $state(false);
	let checking = $state(false);
	let checked = $state(false);
	let progress = $state<UpdateProgress | null>(null);
	let error = $state<string | null>(null);

	async function changePreference(
		event: Event & { currentTarget: HTMLInputElement },
	) {
		const input = event.currentTarget;
		saving = true;
		error = null;
		try {
			await setAutomaticUpdateChecks(input.checked);
		} catch (e) {
			input.checked = status.automatic;
			error = `Couldn’t save update preferences: ${describeError(e)}`;
		} finally {
			saving = false;
		}
	}

	async function check() {
		checking = true;
		checked = false;
		error = null;
		try {
			await checkForUpdate();
			checked = true;
		} catch (e) {
			error = `Couldn’t check for updates: ${describeError(e)}`;
		} finally {
			checking = false;
		}
	}

	async function install(version: string) {
		progress = { phase: 'downloading', percent: null };
		error = null;
		try {
			await installUpdate(version, (event) => (progress = event));
		} catch (e) {
			progress = null;
			error = `Couldn’t update Insight: ${describeError(e)}`;
		}
	}
</script>

<CardSection
	title="Updates"
	description="Installed version: Insight {status.version}"
>
	{#if status.supported}
		<div class="flex flex-col gap-4 text-sm text-neutral-800">
			<label class="flex items-center gap-2 font-medium">
				<input
					type="checkbox"
					class="size-4 shrink-0 accent-neutral-800 focus-visible:focus-ring"
					checked={status.automatic}
					disabled={saving}
					onchange={changePreference}
				/>
				Check GitHub for updates when Insight starts
			</label>
			{#if status.available}
				{@const release = status.available}
				<div class="flex flex-col gap-2">
					<p class="font-semibold">Insight {release.version} is available</p>
					{#if release.notes}
						<p
							class="max-h-48 overflow-y-auto wrap-anywhere whitespace-pre-wrap text-neutral-600"
						>
							{release.notes}
						</p>
					{/if}
					<p>
						Finish any imports or research before updating. Insight will
						download the update and restart.
					</p>
				</div>
			{/if}
			<div class="flex flex-wrap items-center gap-3">
				{#if status.available}
					{@const release = status.available}
					<Button
						variant="solid"
						disabled={checking || saving}
						onclick={() => install(release.version)}
					>
						Update and restart
					</Button>
				{/if}
				<Button variant="outline" disabled={checking} onclick={check}>
					{checking ? 'Checking…' : 'Check for updates'}
				</Button>
				{#if checked && !status.available}
					<p role="status">Insight is up to date.</p>
				{/if}
			</div>
			{#if error}<Alert>{error}</Alert>{/if}
		</div>
	{:else}
		<p class="text-sm text-neutral-500">
			Updates are available in packaged release builds.
		</p>
	{/if}
</CardSection>

{#if progress}
	<Modal title="Updating Insight">
		<p role="status" class="text-sm text-neutral-700">
			{#if progress.phase === 'installing'}
				Installing the update and restarting…
			{:else if progress.percent === null}
				Downloading the update…
			{:else}
				Downloading the update… {progress.percent}%
			{/if}
		</p>
	</Modal>
{/if}
