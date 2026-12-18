<script lang="ts">
	import FileDetail from './FileDetail.svelte';
	import type { PageProps } from './$types';

	let { data, params }: PageProps = $props();
</script>

{#key `${params.collectionId}/${params.fileId}`}
	<FileDetail {data} {...params} />
{/key}
