<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { HTMLLiAttributes } from 'svelte/elements';

	interface Props extends Pick<
		HTMLLiAttributes,
		'style' | 'aria-posinset' | 'aria-setsize' | 'inert'
	> {
		'data-document-id'?: string;
		variant?: 'card' | 'nav';
		active?: boolean;
		selected?: boolean;
		/** Renders the row as a link. */
		href?: string;
		onlinkclick?: (event: MouseEvent) => void;
		/** Renders the row as a button. */
		onclick?: () => void;
		leading?: Snippet;
		actions?: Snippet;
		children: Snippet;
	}

	let {
		variant = 'card',
		active = false,
		selected = false,
		href,
		onlinkclick,
		onclick,
		leading,
		actions,
		children,
		...attributes
	}: Props = $props();

	const rowClasses = $derived(
		variant === 'card'
			? `justify-between gap-4 rounded-lg border px-4 py-3 has-[>a:hover]:border-neutral-400 has-[>a:hover]:shadow-sm ${selected ? 'border-neutral-400 bg-neutral-100' : 'border-neutral-200 bg-white'}`
			: `gap-2 rounded-md px-2 py-1.5 ${active ? 'bg-white font-medium text-neutral-900' : 'text-neutral-600 hover:bg-neutral-200 hover:text-neutral-800'}`,
	);
</script>

<li
	{...attributes}
	class="flex items-center transition-colors {rowClasses}"
	class:nav-row={variant === 'nav'}
>
	{#if leading}
		{@render leading()}
	{/if}
	{#if href}
		<!-- Callers pass already-resolved paths. -->
		<!-- eslint-disable svelte/no-navigation-without-resolve -->
		<a
			{href}
			onclick={onlinkclick}
			class="flex min-w-0 flex-1 flex-col justify-center self-stretch focus-visible:focus-ring"
		>
			{@render children()}
		</a>
		<!-- eslint-enable svelte/no-navigation-without-resolve -->
	{:else if onclick}
		<button
			type="button"
			{onclick}
			aria-current={active ? 'true' : undefined}
			class="min-w-0 flex-1 text-start text-sm focus-visible:focus-ring {variant ===
			'nav'
				? 'self-stretch rounded-sm'
				: 'truncate'}"
		>
			{#if variant === 'nav'}
				<span class="line-clamp-2 wrap-anywhere">{@render children()}</span>
			{:else}
				{@render children()}
			{/if}
		</button>
	{:else}
		<div class="min-w-0 flex-1">
			{@render children()}
		</div>
	{/if}
	{#if actions}
		<div class="shrink-0" class:nav-actions={variant === 'nav'}>
			{@render actions()}
		</div>
	{/if}
</li>

<style>
	/* Reserve action space and keep it tabbable; show it by default on touch. */
	@media (hover: hover) and (not (any-pointer: coarse)) {
		.nav-row:not(:hover, :focus-within) > .nav-actions {
			pointer-events: none;
			opacity: 0;
		}
	}
</style>
