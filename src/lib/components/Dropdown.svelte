<script lang="ts">
	import type { Snippet } from 'svelte';
	import { on } from 'svelte/events';
	import { buttonClasses } from './button-classes';
	import Icon from './Icon.svelte';

	interface Props {
		trigger: Snippet;
		children: Snippet<[close: () => void]>;
	}

	let { trigger, children }: Props = $props();
	const id = $props.id();
	let button: HTMLButtonElement;
	let panel: HTMLDivElement;
	let open = $state(false);

	function close() {
		panel.hidePopover();
	}

	$effect(() => {
		if (!open) return;

		function position() {
			const rect = button.getBoundingClientRect();
			const above = rect.top > window.innerHeight - rect.bottom;
			const available = above ? rect.top : window.innerHeight - rect.bottom;
			panel.style.maxHeight = `${available - 12}px`;
			panel.style.top = above ? 'auto' : `${rect.bottom + 4}px`;
			panel.style.bottom = above
				? `${window.innerHeight - rect.top + 4}px`
				: 'auto';
			panel.style.left = `${Math.min(rect.left, window.innerWidth - panel.offsetWidth - 8)}px`;
		}

		position();
		const resize = on(window, 'resize', position);
		const scroll = on(window, 'scroll', position, { capture: true });
		const focus = on(document, 'focusin', (event) => {
			if (event.target !== button && !panel.contains(event.target as Node))
				close();
		});
		return () => {
			resize();
			scroll();
			focus();
		};
	});
</script>

<button
	bind:this={button}
	type="button"
	popovertarget={id}
	class={buttonClasses('outline', 'sm')}
>
	{@render trigger()}
	<Icon name="chevron-down" />
</button>
<div
	bind:this={panel}
	{id}
	popover="auto"
	ontoggle={(event) => (open = event.newState === 'open')}
	class="fixed inset-auto m-0 w-max max-w-[calc(100vw-1rem)] overflow-y-auto overscroll-contain rounded-lg border border-neutral-200 bg-white p-1 text-sm text-neutral-800 shadow-lg"
>
	{#if open}
		{@render children(close)}
	{/if}
</div>
