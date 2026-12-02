<script lang="ts">
	interface Props {
		title: string;
	}

	let { title }: Props = $props();
</script>

<h2 class="text-sm font-semibold text-neutral-800">
	{title}
</h2>
