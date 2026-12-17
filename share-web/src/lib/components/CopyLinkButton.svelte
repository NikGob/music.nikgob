<script lang="ts">
	import { useLocale } from '$lib/locale.svelte';
	import Icon from './Icon.svelte';

	let { url, onresult }: { url: string; onresult: (ok: boolean) => void } = $props();
	const i18n = useLocale();

	let copied = $state(false);
	let resetTimer: ReturnType<typeof setTimeout> | undefined;

	function legacyCopy(text: string): boolean {
		const area = document.createElement('textarea');
		area.value = text;
		area.setAttribute('readonly', '');
		area.style.position = 'fixed';
		area.style.opacity = '0';
		document.body.appendChild(area);
		area.select();
		let ok = false;
		try {
			ok = document.execCommand('copy');
		} catch {
			ok = false;
		}
		area.remove();
		return ok;
	}

	async function copy() {
		let ok = false;
		try {
			if (navigator.clipboard && window.isSecureContext) {
				await navigator.clipboard.writeText(url);
				ok = true;
			} else {
				ok = legacyCopy(url);
			}
		} catch {
			ok = legacyCopy(url);
		}
		onresult(ok);
		if (!ok) return;
		copied = true;
		clearTimeout(resetTimer);
		resetTimer = setTimeout(() => (copied = false), 1800);
	}

	$effect(() => () => clearTimeout(resetTimer));
</script>

<button
	type="button"
	class={['icon-button', 'state', { copied }]}
	aria-label={i18n.t.copyLink}
	title={i18n.t.copyLink}
	onclick={copy}
>
	{#if copied}
		<span class="glyph pop"><Icon name="check" size={22} /></span>
	{:else}
		<span class="glyph"><Icon name="link" size={20} /></span>
	{/if}
</button>

<style>
	.glyph {
		display: grid;
		place-items: center;
	}

	.copied {
		background: var(--md-primary);
		color: var(--md-on-primary);
	}

	.pop {
		animation: pop var(--dur-spatial) var(--ease-spring);
	}

	@keyframes pop {
		from {
			transform: scale(0.4);
		}
		to {
			transform: none;
		}
	}
</style>
