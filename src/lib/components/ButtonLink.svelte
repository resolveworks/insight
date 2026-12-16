<script lang="ts">
	import type { Snippet } from 'svelte';
	import {
		buttonClasses,
		type ButtonSize,
		type ButtonVariant,
	} from './button-classes';

	interface Props {
		href: string;
		variant: ButtonVariant;
		size?: ButtonSize;
		/** Accessible name for icon-only links. */
		label?: string;
		onclick?: (event: MouseEvent) => void;
		children: Snippet;
	}

	let {
		href,
		variant,
		size = 'md',
		label,
		onclick,
		children,
	}: Props = $props();
</script>

<!-- Callers pass already-resolved paths. -->
<!-- eslint-disable svelte/no-navigation-without-resolve -->
<a
	{href}
	{onclick}
	aria-label={label}
	title={label}
	class={buttonClasses(variant, size)}
>
	{@render children()}
</a>
<!-- eslint-enable svelte/no-navigation-without-resolve -->
