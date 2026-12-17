<script lang="ts">
	import '../app.css';
	import SiteFooter from '$lib/components/SiteFooter.svelte';
	import { initLocale } from '$lib/locale.svelte';
	import type { Snippet } from 'svelte';
	import type { LayoutData } from './$types';

	let { data, children }: { data: LayoutData; children: Snippet } = $props();

	initLocale(() => data.locale);
</script>

<div class="shell">
	<div class="content">{@render children()}</div>
	<SiteFooter />
</div>

<style>
	.shell {
		display: flex;
		flex-direction: column;
		min-block-size: 100dvh;
	}

	.content {
		flex: 1;
		display: flex;
		flex-direction: column;
	}
</style>
