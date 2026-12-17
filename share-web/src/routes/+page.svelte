<script lang="ts">
	import GithubMark from '$lib/components/GithubMark.svelte';
	import LangToggle from '$lib/components/LangToggle.svelte';
	import Logo from '$lib/components/Logo.svelte';
	import ThemeToggle from '$lib/components/ThemeToggle.svelte';
	import { GITHUB_URL, themeCss } from '$lib/components/theme';
	import { useLocale } from '$lib/locale.svelte';
	import type { PageData } from './$types';

	let { data }: { data: PageData } = $props();
	const i18n = useLocale();
	const styleTag = $derived(`<style>${themeCss(data.theme)}</style>`);
</script>

<svelte:head>
	<title>music.nikgob</title>
	<meta name="description" content={i18n.t.homeDescription} />
	<meta name="theme-color" content={data.theme.dark.primary} />
	<meta property="og:type" content="website" />
	<meta property="og:site_name" content="music.nikgob" />
	<meta property="og:title" content="music.nikgob" />
	<meta property="og:description" content={i18n.t.homeDescription} />
	<!-- values are validated as #rrggbb in themeCss -->
	{@html styleTag}
</svelte:head>

<main class="page">
	<section class="card">
		<div class="corner">
			<LangToggle />
			<ThemeToggle />
		</div>
		<div class="mark"><Logo size={88} /></div>
		<h1 class="title">music.nikgob</h1>
		<a class="btn btn-filled state press cta" href={GITHUB_URL} target="_blank" rel="noopener noreferrer">
			<GithubMark size={20} />
			GitHub
		</a>
	</section>
</main>

<style>
	.page {
		flex: 1;
		display: grid;
		place-items: center;
		padding: calc(20px + var(--safe-top)) calc(16px + var(--safe-right)) calc(20px + var(--safe-bottom))
			calc(16px + var(--safe-left));
	}

	.card {
		position: relative;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 18px;
		inline-size: 100%;
		max-inline-size: 400px;
		padding: 48px 28px 36px;
		border-radius: var(--shape-card);
		background: var(--md-surface-container-low);
		border: 1px solid color-mix(in srgb, var(--md-outline-variant) 55%, transparent);
		text-align: center;
		animation: rise var(--dur-spatial) var(--ease-emphasized-decel) both;
	}

	.corner {
		position: absolute;
		inset-block-start: 14px;
		inset-inline-end: 14px;
		display: inline-flex;
		gap: 8px;
	}

	.mark {
		border-radius: 23px;
		animation: pop var(--dur-spatial) var(--ease-spring) 120ms both;
	}

	.title {
		font-size: 2.25rem;
		font-weight: 780;
		font-stretch: 88%;
		line-height: 1.1;
		letter-spacing: -0.02em;
	}

	.cta {
		margin-block-start: 6px;
		min-block-size: 52px;
		padding-inline: 28px;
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

	@keyframes pop {
		from {
			transform: scale(0.6) rotate(-12deg);
		}
		to {
			transform: none;
		}
	}
</style>
