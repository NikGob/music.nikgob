<script lang="ts">
	import { onMount } from 'svelte';
	import CoverPlaceholder from './CoverPlaceholder.svelte';

	let { src, alt }: { src: string | null; alt: string } = $props();

	let failed = $state(false);
	let img: HTMLImageElement | undefined = $state();

	// An error that fires before hydration never reaches onerror.
	onMount(() => {
		if (img && img.complete && img.naturalWidth === 0) failed = true;
	});
</script>

<div class="cover">
	{#if src && !failed}
		<img
			bind:this={img}
			{src}
			{alt}
			width="640"
			height="640"
			decoding="async"
			fetchpriority="high"
			referrerpolicy="no-referrer"
			onerror={() => (failed = true)}
		/>
	{:else}
		<CoverPlaceholder />
	{/if}
</div>

<style>
	.cover {
		position: relative;
		aspect-ratio: 1;
		inline-size: 100%;
		overflow: hidden;
		border-radius: var(--shape-cover);
		background: var(--md-surface-container-highest);
		box-shadow:
			0 1px 2px rgb(0 0 0 / 0.24),
			0 2px 6px 2px rgb(0 0 0 / 0.12);
	}

	/* hairline inner contour so pale covers keep an edge */
	.cover::after {
		content: '';
		position: absolute;
		inset: 0;
		border-radius: inherit;
		box-shadow: inset 0 0 0 1px color-mix(in srgb, var(--md-on-surface) 12%, transparent);
		pointer-events: none;
	}

	img {
		inline-size: 100%;
		block-size: 100%;
		object-fit: cover;
	}
</style>
