<script lang="ts">
	import { FLOWER_PATH, NOTE_PATH } from './logo-paths';
</script>

<svg class="placeholder" viewBox="0 0 108 108" aria-hidden="true" focusable="false">
	<rect width="108" height="108" class="bg" />
	<path class="flower" d={FLOWER_PATH} transform="translate(54 54) scale(1.18) translate(-54 -53.3)" />
	<path class="note" d={NOTE_PATH} transform="translate(54 54) scale(1.1) translate(-55.6 -54.2)" />
</svg>

<style>
	.placeholder {
		inline-size: 100%;
		block-size: 100%;
	}

	.bg {
		fill: var(--md-primary-container);
	}

	.flower {
		fill: var(--md-on-primary-container);
		fill-opacity: 0.14;
	}

	.note {
		fill: var(--md-on-primary-container);
	}
</style>
