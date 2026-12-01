<script lang="ts">
	import { untrack } from 'svelte';
	import Alert from './Alert.svelte';
	import Button from './Button.svelte';
	import Icon from './Icon.svelte';
	import Input from './Input.svelte';
	import { FIND_DEBOUNCE_MS } from './document-reader.js';
	import type { Passage } from '#lib/types/documents.js';

	interface Props {
		/** The find the page is showing, as the URL committed it. */
		query: string;
		/** Every match the backend returned for that find, in document order. */
		matches: Passage[];
		/** Zero-based index of the match on screen. */
		activeMatch: number;
		/** The most matches one find returns. */
		limit: number;
		error: string | null;
		disabled?: boolean;
		/** Called once typing settles, with the literal text to find. */
		onfind: (query: string) => void;
		onprevious: () => void;
		onnext: () => void;
		onclear: () => void;
	}

	let {
		query,
		matches,
		activeMatch,
		limit,
		error,
		disabled = false,
		onfind,
		onprevious,
		onnext,
		onclear,
	}: Props = $props();

	/** What the user is typing; committed to the URL once typing settles. */
	let draft = $state(untrack(() => query));
	/** The find the box last reflected, so a new one can be told from its own echo. */
	let shown = untrack(() => query);
	let timer: ReturnType<typeof setTimeout> | undefined;

	// A find committed elsewhere by the page (a cleared link, another document)
	// replaces what was typed; the echo of a find typed here does not.
	$effect(() => {
		const committed = query;
		if (committed === shown) return;
		shown = committed;
		if (timer !== undefined) return;
		draft = committed;
	});

	$effect(() => {
		return () => clearTimeout(timer);
	});

	const pending = $derived(draft.trim() !== query.trim());
	const readout = $derived(
		pending
			? 'Finding…'
			: matches.length > 0
				? `${activeMatch + 1} of ${matches.length}`
				: query.trim() !== ''
					? 'No matches'
					: '',
	);
	const canGoBack = $derived(matches.length > 0 && activeMatch > 0);
	const canGoForward = $derived(
		matches.length > 0 && activeMatch < matches.length - 1,
	);

	function schedule(value: string) {
		clearTimeout(timer);
		draft = value;
		if (value.trim() === '') {
			timer = undefined;
			onclear();
			return;
		}
		timer = setTimeout(() => {
			timer = undefined;
			onfind(value);
		}, FIND_DEBOUNCE_MS);
	}

	function clear() {
		clearTimeout(timer);
		timer = undefined;
		draft = '';
		onclear();
	}
</script>

<div class="flex flex-col gap-2">
	<div class="flex items-end gap-2">
		<div class="min-w-0 flex-1">
			<Input
				id="document-find"
				label="Find in document"
				placeholder="Find a literal phrase in the whole document"
				{disabled}
				value={draft}
				oninput={schedule}
			/>
		</div>
		<div class="flex items-center gap-1">
			<Button
				variant="outline"
				size="icon"
				label="Previous match"
				disabled={!canGoBack}
				onclick={onprevious}
			>
				<Icon name="chevron-left" size="sm" />
			</Button>
			<Button
				variant="outline"
				size="icon"
				label="Next match"
				disabled={!canGoForward}
				onclick={onnext}
			>
				<Icon name="chevron-right" size="sm" />
			</Button>
			{#if draft !== ''}
				<Button variant="ghost" size="icon" label="Clear find" onclick={clear}>
					<Icon name="close" size="sm" />
				</Button>
			{/if}
		</div>
	</div>
	{#if error}
		<Alert>{error}</Alert>
	{:else}
		{#if readout}
			<p class="text-sm text-neutral-600" role="status" aria-live="polite">
				{readout}
			</p>
		{/if}
		{#if matches.length >= limit}
			<p class="text-sm text-neutral-500">
				Showing the first {limit} matches.
			</p>
		{/if}
	{/if}
</div>
