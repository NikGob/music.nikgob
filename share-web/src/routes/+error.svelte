<script lang="ts">
	import { page } from '$app/state';
	import Icon from '$lib/components/Icon.svelte';
	import LangToggle from '$lib/components/LangToggle.svelte';
	import { FLOWER_PATH } from '$lib/components/logo-paths';
	import ThemeToggle from '$lib/components/ThemeToggle.svelte';
	import { useLocale } from '$lib/locale.svelte';

	const i18n = useLocale();

	const heading = $derived.by(() => {
		switch (page.status) {
			case 404:
				return i18n.t.errorNotFound;
			case 429:
				return i18n.t.errorTooManyRequests;
			default:
				return i18n.t.errorGeneric;
		}
	});

	const detail = $derived.by(() => {
		const message = page.error?.message?.trim() ?? '';
		if (
			!message ||
			message === heading ||
			message === 'Not Found' ||
			message === 'Internal Error' ||
			message === 'Карточка не найдена' ||
			message === 'Card not found'
		) {
			return '';
		}
		return message;
	});
</script>

<svelte:head>
	<title>{heading} · music.nikgob</title>
	<meta name="robots" content="noindex" />
	<meta name="theme-color" content="#6750A4" />
</svelte:head>

<main class="page">
	<section class="card">
		<div class="corner">
			<LangToggle />
			<ThemeToggle />
		</div>
		<div class="badge" aria-hidden="true">
			<svg viewBox="0 0 108 108" class="flower">
				<path d={FLOWER_PATH} transform="translate(54 54) scale(1.85) translate(-54 -53.3)" />
			</svg>
			<span class="code">{page.status}</span>
		</div>
		<h1 class="title">{heading}</h1>
		{#if detail}
			<p class="detail">{detail}</p>
		{/if}
		<a class="btn btn-filled state press cta" href="/">
			<Icon name="home" size={20} />
			{i18n.t.goHome}
		</a>
	</section>
</main>

<style>
	.page {
		display: grid;
		place-items: center;
		min-block-size: 100dvh;
		padding: calc(20px + var(--safe-top)) calc(16px + var(--safe-right)) calc(20px + var(--safe-bottom))
			calc(16px + var(--safe-left));
	}

	.card {
		position: relative;
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 12px;
		inline-size: 100%;
		max-inline-size: 420px;
		padding: 40px 28px 30px;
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

	.badge {
		position: relative;
		display: grid;
		place-items: center;
		inline-size: 132px;
		block-size: 132px;
		margin-block-end: 6px;
	}

	.flower {
		position: absolute;
		inset: 0;
		inline-size: 100%;
		block-size: 100%;
		fill: var(--md-primary-container);
		animation: spin-in 900ms var(--ease-spatial) both;
	}

	.code {
		position: relative;
		color: var(--md-on-primary-container);
		font-size: 2.5rem;
		font-weight: 800;
		font-stretch: 80%;
		letter-spacing: -0.02em;
		font-variant-numeric: tabular-nums;
	}

	.title {
		font-size: 1.625rem;
		font-weight: 740;
		font-stretch: 90%;
		line-height: 1.15;
		letter-spacing: -0.01em;
	}

	.detail {
		color: var(--md-on-surface-variant);
		font-size: 0.9375rem;
	}

	.cta {
		margin-block-start: 12px;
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

	@keyframes spin-in {
		from {
			transform: rotate(-60deg) scale(0.7);
		}
		to {
			transform: none;
		}
	}
</style>
