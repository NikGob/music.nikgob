<script lang="ts">
	import { useLocale } from '$lib/locale.svelte';
	import Icon from './Icon.svelte';
	import { toggleTheme } from './theme';

	const i18n = useLocale();
</script>

<!-- The visible icon follows CSS (data-theme / system scheme), so SSR and hydration agree. -->
<button
	type="button"
	class="icon-button state toggle"
	aria-label={i18n.t.toggleTheme}
	title={i18n.t.toggleTheme}
	onclick={() => toggleTheme()}
>
	<span class="glyph sun"><Icon name="sun" size={22} /></span>
	<span class="glyph moon"><Icon name="moon" size={20} /></span>
</button>

<style>
	.toggle {
		overflow: hidden;
	}

	.glyph {
		grid-area: 1 / 1;
		display: grid;
		place-items: center;
		transition:
			transform var(--dur-spatial) var(--ease-spatial),
			opacity var(--dur-effects) var(--ease-effects);
	}

	/* light scheme: offer the moon */
	.sun {
		opacity: 0;
		transform: rotate(-90deg) scale(0.4);
	}

	.moon {
		opacity: 1;
		transform: none;
	}

	:global(html[data-theme='dark']) .sun {
		opacity: 1;
		transform: none;
	}

	:global(html[data-theme='dark']) .moon {
		opacity: 0;
		transform: rotate(90deg) scale(0.4);
	}

	@media (prefers-color-scheme: dark) {
		:global(html:not([data-theme='light'])) .sun {
			opacity: 1;
			transform: none;
		}

		:global(html:not([data-theme='light'])) .moon {
			opacity: 0;
			transform: rotate(90deg) scale(0.4);
		}
	}
</style>
