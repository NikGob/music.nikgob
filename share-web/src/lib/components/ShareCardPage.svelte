<script lang="ts">
	import {
		formatCardDescription,
		formatParentLabel,
		formatTotalDuration,
		formatTrackCount
	} from '$lib/i18n';
	import { useLocale } from '$lib/locale.svelte';
	import { formatDuration, SERVICES } from '$lib/services';
	import type { CardPageData } from '$lib/types';
	import CopyLinkButton from './CopyLinkButton.svelte';
	import Cover from './Cover.svelte';
	import Icon from './Icon.svelte';
	import LangToggle from './LangToggle.svelte';
	import Logo from './Logo.svelte';
	import ServiceList from './ServiceList.svelte';
	import Snackbar, { type Toast } from './Snackbar.svelte';
	import ThemeToggle from './ThemeToggle.svelte';
	import TrackList from './TrackList.svelte';
	import { OG_TYPE, RELEASES_URL, themeCss } from './theme';

	let { data }: { data: CardPageData } = $props();
	const i18n = useLocale();

	const card = $derived(data.card);
	const artist = $derived(card.artist.trim());
	const pageTitle = $derived(
		`${artist ? `${artist} — ${card.title}` : card.title} · music.nikgob`
	);
	const ogDescription = $derived(formatCardDescription(card, SERVICES, i18n.locale));
	const styleTag = $derived(`<style>${themeCss(data.theme)}</style>`);

	const meta = $derived.by(() => {
		const parts: string[] = [];
		if (card.kind === 'track') {
			if (card.album && card.album.trim() && card.album.trim() !== card.title.trim()) {
				parts.push(card.album.trim());
			}
			const d = formatDuration(card.duration_ms);
			if (d) parts.push(d);
		} else if (card.tracks.length > 0) {
			parts.push(formatTrackCount(card.tracks.length, i18n.locale));
			const total = formatTotalDuration(card.tracks, i18n.locale);
			if (total) parts.push(total);
		}
		return parts;
	});

	const coverAlt = $derived(artist ? `${card.title} — ${artist}` : card.title);
	const parentLabel = $derived(
		data.parent ? formatParentLabel(data.parent.kind, data.parent.title, i18n.locale) : ''
	);

	let toast = $state<Toast | null>(null);
	let toastSeq = 0;
	let appMissToastId: number | null = null;

	function notify(text: string, action?: Toast['action']): number {
		const id = ++toastSeq;
		toast = { id, text, action };
		return id;
	}

	function dismissAppMiss() {
		if (toast && toast.id === appMissToastId) {
			toast = null;
			appMissToastId = null;
		}
	}
</script>

<svelte:head>
	<title>{pageTitle}</title>
	<link rel="canonical" href={data.canonicalUrl} />
	<meta name="description" content={ogDescription} />
	<meta name="theme-color" content={data.theme.dark.primary} />

	<meta property="og:type" content={OG_TYPE[card.kind]} />
	<meta property="og:site_name" content="music.nikgob" />
	<meta property="og:title" content={artist ? `${artist} — ${card.title}` : card.title} />
	<meta property="og:description" content={ogDescription} />
	<meta property="og:url" content={data.canonicalUrl} />
	{#if card.cover_url}
		<meta property="og:image" content={card.cover_url} />
		<meta property="og:image:alt" content={coverAlt} />
	{/if}

	<meta name="twitter:card" content="summary" />
	<meta name="twitter:title" content={artist ? `${artist} — ${card.title}` : card.title} />
	<meta name="twitter:description" content={ogDescription} />
	{#if card.cover_url}
		<meta name="twitter:image" content={card.cover_url} />
	{/if}

	<!-- values are validated as #rrggbb in themeCss -->
	{@html styleTag}
</svelte:head>

<div class="page">
	{#if data.parent}
		<nav class="crumbs" aria-label={i18n.t.backAria}>
			<a class="crumb state press" href={data.parent.href}>
				<Icon name="arrow-back" size={18} />
				<span class="crumb-text" dir="auto">{parentLabel}</span>
			</a>
		</nav>
	{/if}

	<main class="card">
		<header class="bar">
			<a class="brand" href="/" aria-label={i18n.t.brandHomeAria}>
				<Logo size={28} />
				<span class="brand-name">music.nikgob</span>
			</a>
			<span class="bar-actions">
				<CopyLinkButton
					url={data.canonicalUrl}
					onresult={(ok) => notify(ok ? i18n.t.linkCopied : i18n.t.copyFailed)}
				/>
				<LangToggle />
				<ThemeToggle />
			</span>
		</header>

		<div class="layout">
			<section class="hero">
				<div class="cover-wrap">
					{#key card.cover_url}
						<Cover src={card.cover_url} alt={coverAlt} />
					{/key}
				</div>
				<div class="titles">
					<h1 class="title" dir="auto">{card.title}</h1>
					{#if artist}
						<p class="artist" dir="auto">{artist}</p>
					{/if}
					{#if meta.length > 0}
						<p class="meta">
							{#each meta as part, i (i)}
								{#if i > 0}<span class="dot" aria-hidden="true">·</span>{/if}
								<span dir="auto">{part}</span>
							{/each}
						</p>
					{/if}
				</div>
			</section>

			<section class="actions" aria-label={i18n.t.whereToListenAria}>
				<ServiceList
					links={card.links}
					openAppUrl={data.openAppUrl}
					onappmiss={() => {
						appMissToastId = notify(i18n.t.appOpenFailed, {
							label: i18n.t.download,
							href: RELEASES_URL
						});
					}}
					onappopen={dismissAppMiss}
				/>
				{#if card.kind !== 'track' && card.tracks.length > 0}
					{#key card.id}
						<TrackList {card} />
					{/key}
				{/if}
			</section>
		</div>
	</main>
</div>

<Snackbar
	{toast}
	ondismiss={() => {
		toast = null;
		appMissToastId = null;
	}}
/>

<style>
	.page {
		flex: 1;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 14px;
		padding: calc(16px + var(--safe-top)) calc(12px + var(--safe-right)) calc(20px + var(--safe-bottom))
			calc(12px + var(--safe-left));
	}

	.crumbs {
		inline-size: 100%;
		max-inline-size: 500px;
		display: flex;
		animation: rise var(--dur-spatial) var(--ease-emphasized-decel) both;
	}

	.crumb {
		display: inline-flex;
		align-items: center;
		gap: 8px;
		max-inline-size: 100%;
		min-block-size: 40px;
		padding: 0 18px 0 12px;
		border-radius: var(--shape-full);
		background: var(--md-surface-container-high);
		color: var(--md-on-surface);
		font-size: 0.875rem;
		font-weight: 580;
	}

	.crumb-text {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.card {
		inline-size: 100%;
		max-inline-size: 500px;
		padding: 12px 16px 20px;
		border-radius: var(--shape-card);
		background: var(--md-surface-container-low);
		border: 1px solid color-mix(in srgb, var(--md-outline-variant) 55%, transparent);
		animation: rise var(--dur-spatial) var(--ease-emphasized-decel) both;
	}

	.bar {
		display: flex;
		align-items: center;
		gap: 10px;
		min-block-size: 48px;
		margin-block-end: 12px;
	}

	.brand {
		display: inline-flex;
		align-items: center;
		gap: 8px;
		min-inline-size: 0;
		min-block-size: 48px;
		border-radius: 12px;
	}

	.brand-name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.9375rem;
		font-weight: 700;
		font-stretch: 92%;
		letter-spacing: -0.005em;
	}

	.bar-actions {
		display: inline-flex;
		gap: 8px;
		margin-inline-start: auto;
	}

	.layout {
		display: flex;
		flex-direction: column;
		gap: 22px;
	}

	.hero {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 20px;
	}

	.cover-wrap {
		inline-size: min(100%, 340px);
		animation: cover-in var(--dur-spatial) var(--ease-spatial) 80ms both;
	}

	.titles {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 6px;
		inline-size: 100%;
		text-align: center;
	}

	.title {
		font-size: clamp(1.75rem, 1.35rem + 1.8vw, 2.375rem);
		font-weight: 760;
		font-stretch: 88%;
		line-height: 1.08;
		letter-spacing: -0.02em;
		overflow-wrap: anywhere;
		text-wrap: balance;
	}

	.artist {
		font-size: 1.125rem;
		font-weight: 500;
		color: var(--md-primary);
		line-height: 1.3;
		overflow-wrap: anywhere;
	}

	.meta {
		display: flex;
		flex-wrap: wrap;
		justify-content: center;
		gap: 0 8px;
		color: var(--md-on-surface-variant);
		font-size: 0.875rem;
		font-weight: 500;
		font-variant-numeric: tabular-nums;
	}

	.dot {
		opacity: 0.7;
	}

	.actions {
		display: flex;
		flex-direction: column;
		gap: 16px;
	}

	/* 360–399px phones: keep the bar on one line */
	@media (max-width: 399px) {
		.page {
			padding-inline: calc(8px + var(--safe-left)) calc(8px + var(--safe-right));
		}

		.card {
			padding-inline: 14px;
		}

		.bar {
			gap: 8px;
		}

		.brand {
			gap: 6px;
		}

		.brand-name {
			font-size: 0.875rem;
		}
	}

	@media (min-width: 480px) {
		.page {
			padding-block-start: calc(28px + var(--safe-top));
		}

		.card {
			padding: 14px 24px 26px;
		}
	}

	/* wide screens: hero on the left stays put, services and tracks scroll on the right */
	@media (min-width: 1080px) {
		.page {
			justify-content: center;
			padding-block: 40px;
		}

		.crumbs,
		.card {
			max-inline-size: 960px;
		}

		.card {
			padding: 18px 32px 32px;
		}

		.layout {
			display: grid;
			grid-template-columns: minmax(0, 380px) minmax(0, 1fr);
			align-items: start;
			gap: 40px;
		}

		.hero {
			position: sticky;
			top: 24px;
			align-items: stretch;
		}

		.cover-wrap {
			inline-size: 100%;
		}

		.titles {
			align-items: flex-start;
			text-align: start;
		}

		.meta {
			justify-content: flex-start;
		}

		.actions {
			padding-block-start: 4px;
		}
	}

	@media (min-width: 1680px) {
		.crumbs,
		.card {
			max-inline-size: 1040px;
		}

		.layout {
			grid-template-columns: minmax(0, 420px) minmax(0, 1fr);
			gap: 48px;
		}
	}

	@keyframes rise {
		from {
			opacity: 0;
			transform: translateY(16px);
		}
		to {
			opacity: 1;
			transform: none;
		}
	}

	@keyframes cover-in {
		from {
			transform: scale(0.92);
		}
		to {
			transform: none;
		}
	}
</style>
