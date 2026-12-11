<script lang="ts">
	import DocumentDetail from './DocumentDetail.svelte';
	import type { PageProps } from './$types';

	let { data, params }: PageProps = $props();
</script>

{#key `${params.collectionId}/${params.documentId}`}
	<DocumentDetail {data} {...params} />
{/key}
