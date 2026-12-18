<script lang="ts" module>
	export type IconName =
		| 'arrow-back'
		| 'arrow-forward'
		| 'link'
		| 'check'
		| 'sun'
		| 'moon'
		| 'expand'
		| 'chevron'
		| 'home'
		| 'tv'
		| 'copy';
</script>

<script lang="ts">
	let { name, size = 24 }: { name: IconName; size?: number } = $props();
</script>

<svg
	class="icon"
	viewBox="0 0 24 24"
	width={size}
	height={size}
	fill="none"
	stroke="currentColor"
	stroke-width="2"
	stroke-linecap="round"
	stroke-linejoin="round"
	aria-hidden="true"
	focusable="false"
>
	{#if name === 'arrow-back'}
		<path d="M19 12H5M11 18l-6-6 6-6" />
	{:else if name === 'arrow-forward'}
		<path d="M5 12h14M13 6l6 6-6 6" />
	{:else if name === 'link'}
		<path d="M10 14a4.5 4.5 0 0 0 6.36 0l3.18-3.18a4.5 4.5 0 0 0-6.36-6.36L12 5.64" />
		<path d="M14 10a4.5 4.5 0 0 0-6.36 0l-3.18 3.18a4.5 4.5 0 0 0 6.36 6.36L12 18.36" />
	{:else if name === 'check'}
		<path class="check" pathLength="1" d="M5 12.5l4.5 4.5L19 7.5" />
	{:else if name === 'sun'}
		<circle cx="12" cy="12" r="4" />
		<path
			d="M12 2.5v2M12 19.5v2M4.6 4.6l1.4 1.4M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4L6 18M18 6l1.4-1.4"
		/>
	{:else if name === 'moon'}
		<path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z" />
	{:else if name === 'expand'}
		<path d="M6 9.5l6 6 6-6" />
	{:else if name === 'chevron'}
		<path d="M9.5 6l6 6-6 6" />
	{:else if name === 'home'}
		<path d="M4 10.5L12 4l8 6.5V19a1 1 0 0 1-1 1h-4.5v-5.5h-5V20H5a1 1 0 0 1-1-1z" />
	{:else if name === 'tv'}
		<rect x="2.5" y="4.5" width="19" height="13" rx="2.5" />
		<path d="M8.5 20.5h7" />
	{:else if name === 'copy'}
		<rect x="9" y="9" width="11" height="11" rx="2" />
		<path d="M6 15H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v1" />
	{/if}
</svg>

<style>
	.icon {
		display: block;
		flex: none;
	}

	.check {
		stroke-dasharray: 1;
		stroke-dashoffset: 1;
		animation: draw 420ms var(--ease-emphasized-decel) 60ms forwards;
	}

	@keyframes draw {
		to {
			stroke-dashoffset: 0;
		}
	}
</style>
