<script lang="ts">
	import ShareCardPage from '$lib/components/ShareCardPage.svelte';
	import { themeCss } from '$lib/components/theme';
	import { formatCardDescription } from '$lib/i18n';
	import { useLocale } from '$lib/locale.svelte';
	import { SERVICES } from '$lib/services';
	import { buildStatelessCardPageData, decodeStatelessTokenBrowser } from '$lib/stateless-playlist';
	import type { CardPageData } from '$lib/types';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();
	const i18n = useLocale();

	let hashState = $state<'loading' | 'ready' | 'error'>('loading');
	let hashPageData = $state<CardPageData | null>(null);

	$effect(() => {
		if (data.mode !== 'hash') return;
		const hashTheme = data.theme;
		let cancelled = false;
		let requestGen = 0;

		async function decodeFromHash() {
			const gen = ++requestGen;
			const capturedUrl = window.location.href;
			const raw = window.location.hash.replace(/^#/, '').replace(/^d=/, '').trim();
			if (!raw) {
				if (!cancelled && gen === requestGen) {
					hashPageData = null;
					hashState = 'error';
				}
				return;
			}
			const card = await decodeStatelessTokenBrowser(raw);
			if (cancelled || gen !== requestGen) return;
			if (!card) {
				hashPageData = null;
				hashState = 'error';
				return;
			}
			const ogDescription = formatCardDescription(card, SERVICES, i18n.locale);
			hashPageData = buildStatelessCardPageData(card, capturedUrl, hashTheme, ogDescription);
			hashState = 'ready';
		}

		decodeFromHash();
		const onHashChange = () => {
			hashPageData = null;
			hashState = 'loading';
			decodeFromHash();
		};
		window.addEventListener('hashchange', onHashChange);
		return () => {
			cancelled = true;
			requestGen++;
			window.removeEventListener('hashchange', onHashChange);
		};
	});

	const fallbackStyleTag = $derived(
		data.mode === 'hash' ? `<style>${themeCss(data.theme)}</style>` : ''
	);
</script>

<svelte:head>
	{#if data.mode === 'hash' && !(hashState === 'ready' && hashPageData)}
		<title>{i18n.t.kindPlaylist} · music.nikgob</title>
		{@html fallbackStyleTag}
	{/if}
</svelte:head>

{#if data.mode === 'ssr'}
	<ShareCardPage data={data.pageData} />
{:else if hashState === 'ready' && hashPageData}
	<ShareCardPage data={hashPageData} />
{:else}
	<main class="fallback-page">
		<section class="fallback-card">
			{#if hashState === 'loading'}
				<p class="fallback-msg">{i18n.t.loadingAria}…</p>
			{:else}
				<h1 class="fallback-code">404</h1>
				<p class="fallback-msg">{i18n.t.errorPlaylistNotFound}</p>
				<a class="btn btn-filled state press" href="/">{i18n.t.goHome}</a>
			{/if}
		</section>
	</main>
{/if}

<style>
	.fallback-page {
		flex: 1;
		display: grid;
		place-items: center;
		padding: 24px 16px;
	}

	.fallback-card {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 14px;
		inline-size: 100%;
		max-inline-size: 400px;
		padding: 36px 24px;
		border-radius: var(--shape-card);
		background: var(--md-surface-container-low);
		border: 1px solid color-mix(in srgb, var(--md-outline-variant) 55%, transparent);
		text-align: center;
	}

	.fallback-code {
		font-size: 3rem;
		font-weight: 780;
		line-height: 1;
		color: var(--md-primary);
	}

	.fallback-msg {
		color: var(--md-on-surface-variant);
		font-size: 1rem;
	}
</style>
