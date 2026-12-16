<script lang="ts">
	interface Item {
		id: string;
		label: string;
		href: string;
	}

	interface Props {
		label: string;
		items: Item[];
		activeId: string;
		variant?: 'tabs' | 'switch';
		onNavigate?: (event: MouseEvent, href: string) => void;
	}

	let {
		label,
		items,
		activeId,
		variant = 'tabs',
		onNavigate,
	}: Props = $props();
</script>

<!-- Callers pass already-resolved paths. -->
<!-- eslint-disable svelte/no-navigation-without-resolve -->
<nav
	aria-label={label}
	class="flex flex-wrap gap-1 {variant === 'switch'
		? 'rounded-lg border border-neutral-300 bg-neutral-200/70 p-0.5'
		: ''}"
>
	{#each items as item (item.id)}
		{@const active = item.id === activeId}
		<a
			href={item.href}
			onclick={(event) => onNavigate?.(event, item.href)}
			class="text-sm font-medium transition-colors focus-visible:focus-ring {variant ===
			'switch'
				? 'rounded-md px-3 py-1.5 text-neutral-600 hover:text-neutral-900 aria-[current=page]:bg-white aria-[current=page]:text-neutral-900 aria-[current=page]:shadow-sm'
				: 'rounded-t-md border-b-2 border-transparent px-4 py-2 text-neutral-500 hover:text-neutral-800 aria-[current=page]:border-neutral-800 aria-[current=page]:text-neutral-800'}"
			aria-current={active ? 'page' : undefined}
		>
			{item.label}
		</a>
	{/each}
</nav>
<!-- eslint-enable svelte/no-navigation-without-resolve -->
