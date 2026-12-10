<script lang="ts">
	import ShareCardPage from '$lib/components/ShareCardPage.svelte';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();
</script>

<ShareCardPage {data} />
