<script lang="ts">
	import { FLOWER_PATH, NOTE_PATH } from './logo-paths';

	let {
		size = 32,
		class: className = ''
	}: {
		size?: number;
		class?: string;
	} = $props();

	const compact = $derived(size <= 44);
</script>

<!-- Exact 9-lobed MD3E Cookie silhouette from the desktop/mobile app icon,
     cropped tightly around the cookie bounds (25.9..82.1 × 25.5..81.1). -->
<svg
	class={['logo', className]}
	viewBox="24 23.5 60 60"
	width={size}
	height={size}
	aria-hidden="true"
	focusable="false"
>
	<path fill="var(--md-primary)" d={FLOWER_PATH} />
	<g transform={compact ? 'translate(-8.1 -8.1) scale(1.15)' : 'translate(-4.3 -4.3) scale(1.08)'}>
		<path fill="var(--md-on-primary)" d={NOTE_PATH} />
	</g>
</svg>

<style>
	.logo {
		display: block;
		flex: none;
	}
</style>
