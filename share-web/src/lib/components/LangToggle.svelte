<script lang="ts">
	import { useLocale } from '$lib/locale.svelte';

	const i18n = useLocale();
</script>

<button
	type="button"
	class="icon-button state lang-toggle"
	aria-label={i18n.t.switchLangAria}
	title={i18n.t.switchLangAria}
	onclick={() => i18n.toggle()}
>
	<span class="badge">{i18n.t.langBadge}</span>
</button>

<style>
	.lang-toggle {
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.04em;
	}

	.badge {
		line-height: 1;
	}
</style>
