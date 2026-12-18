<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		sidebar: Snippet;
		hideSidebar?: boolean;
		children: Snippet;
	}

	let { sidebar, hideSidebar = false, children }: Props = $props();
</script>

<div class="flex h-full overflow-hidden">
	<aside
		hidden={hideSidebar}
		class="flex w-1/4 max-w-64 min-w-52 shrink-0 flex-col overflow-hidden border-e border-neutral-200 bg-neutral-100"
	>
		{@render sidebar()}
	</aside>
	<div class="min-w-0 flex-1 overflow-hidden bg-neutral-50">
		{@render children()}
	</div>
</div>
