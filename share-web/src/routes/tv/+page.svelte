<script lang="ts">
	import { onMount } from 'svelte';
	import Icon from '$lib/components/Icon.svelte';
	import LangToggle from '$lib/components/LangToggle.svelte';
	import Logo from '$lib/components/Logo.svelte';
	import Snackbar, { type Toast } from '$lib/components/Snackbar.svelte';
	import ThemeToggle from '$lib/components/ThemeToggle.svelte';
	import { useLocale } from '$lib/locale.svelte';
	import type { PageData } from './$types';
	import { isAndroidUserAgent } from '$lib/mesh-pair';
	import { buildAndroidTvPairIntent, resolveTvPair, shouldScrubTvUrl } from '$lib/tv-pair';

	let { data }: { data: PageData } = $props();
	const i18n = useLocale();

	let toast = $state<Toast | null>(null);
	let toastSeq = 0;
	let copied = $state(false);
	let copyAttempt = 0;
	let copyReset: ReturnType<typeof setTimeout> | undefined;
	let launchTimer: ReturnType<typeof setTimeout> | undefined;
	let mountedPair = $state<ReturnType<typeof resolveTvPair> | null>(null);
	const pair = $derived(mountedPair ?? data);
	const isAndroid = isAndroidUserAgent(
		typeof navigator !== 'undefined' ? navigator.userAgent : undefined
	);
	const openHref = $derived(isAndroid ? buildAndroidTvPairIntent(pair.code) : pair.deepLink);

	function notify(text: string): void {
		toast = { id: ++toastSeq, text };
	}

	function onOpen(): void {
		clearTimeout(launchTimer);
		notify(i18n.t.tvOpeningToast);
	}

	function legacyCopy(text: string): boolean {
		const area = document.createElement('textarea');
		area.value = text;
		area.readOnly = true;
		area.style.position = 'fixed';
		area.style.opacity = '0';
		try {
			document.body.appendChild(area);
			area.select();
			return document.execCommand('copy');
		} catch {
			return false;
		} finally {
			area.remove();
		}
	}

	async function copyCode(): Promise<void> {
		const { code } = pair;
		if (!code) return;
		const attempt = ++copyAttempt;
		let ok = false;
		try {
			if (navigator.clipboard && window.isSecureContext) {
				await navigator.clipboard.writeText(code);
				ok = true;
			}
		} catch {
			// A browser may expose the Clipboard API but deny the write.
		}

		if (attempt !== copyAttempt || code !== pair.code) return;
		copied = ok || legacyCopy(code);
		notify(copied ? i18n.t.tvCodeCopied : i18n.t.tvCopyCodeFailed);
		clearTimeout(copyReset);
		if (copied) copyReset = setTimeout(() => (copied = false), 2000);
	}

	onMount(() => {
		const url = new URL(window.location.href);
		const resolved = resolveTvPair(url.searchParams, url.hash);
		mountedPair = resolved;
		if (shouldScrubTvUrl(url)) {
			url.searchParams.delete('code');
			url.hash = '';
			window.history.replaceState(null, '', url.pathname + url.search);
		}
		// Only auto-launch off Android: Android must rely on the user-tapped
		// package-pinned intent:// button instead of an automatic nikgob:// redirect.
		if (resolved.code && !isAndroid) {
			launchTimer = setTimeout(() => {
				onOpen();
				window.location.href = resolved.deepLink;
			}, 120);
		}
		return () => {
			copyAttempt++;
			clearTimeout(launchTimer);
			clearTimeout(copyReset);
		};
	});
</script>

<svelte:head>
	<title>{i18n.t.tvTitle} · music.nikgob</title>
	<meta name="description" content={i18n.t.tvDescription} />
	<meta name="robots" content="noindex, nofollow" />
</svelte:head>

<main class="page">
	<section class="card">
		<header class="bar">
			<a class="brand" href="/" aria-label={i18n.t.brandHomeAria}>
				<Logo size={28} />
				<span class="brand-name">music.nikgob</span>
			</a>
			<span class="bar-actions">
				<LangToggle />
				<ThemeToggle />
			</span>
		</header>

		<div class="hero">
			<div class="emblem" aria-hidden="true">
				<Icon name="tv" size={40} />
			</div>
			<h1 class="title">{i18n.t.tvTitle}</h1>

			{#if pair.formattedCode}
				<div class="code-box">
					<span class="code-label" class:copied>
						{copied ? i18n.t.tvCodeCopied : i18n.t.tvCodeLabel}
					</span>
					<div class="code-row">
						<span class="visually-hidden">{pair.formattedCode}</span>
						<div class="code-value" aria-hidden="true">
							{#each pair.formattedCode.split(' ') as group}
								<span class="digit-group">
									{#each group as digit}
										<span class="digit">{digit}</span>
									{/each}
								</span>
							{/each}
						</div>
						<button
							type="button"
							class="icon-button state copy-btn"
							class:copied
							aria-label={i18n.t.tvCopyCode}
							title={i18n.t.tvCopyCode}
							onclick={copyCode}
						>
							<Icon name={copied ? 'check' : 'copy'} size={22} />
						</button>
					</div>
				</div>
			{/if}

			<a
				class="btn btn-filled state press cta"
				href={openHref}
				onclick={onOpen}
			>
				<Logo size={22} />
				<span>{i18n.t.tvOpenApp}</span>
			</a>

			<p
				class="hint"
				class:fallback={!pair.formattedCode}
				class:invalid={!pair.formattedCode && pair.hasRawCode}
			>
				{#if pair.formattedCode}
					{i18n.t.tvManualHintPrefix} <strong class="hint-code">{pair.formattedCode}</strong>
				{:else if pair.hasRawCode}
					{i18n.t.tvInvalidCodeHint}
				{:else}
					{i18n.t.tvNoCodeHint}
				{/if}
			</p>
		</div>
	</section>
</main>

<Snackbar {toast} duration={2800} ondismiss={() => (toast = null)} />

<style>
	.page {
		flex: 1;
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		place-items: center;
		padding: calc(20px + var(--safe-top)) calc(16px + var(--safe-right))
			calc(20px + var(--safe-bottom)) calc(16px + var(--safe-left));
		background:
			radial-gradient(ellipse at 32% 30%, color-mix(in srgb, var(--md-primary) 10%, transparent), transparent 58%),
			radial-gradient(ellipse at 72% 58%, color-mix(in srgb, var(--md-tertiary) 8%, transparent), transparent 54%);
	}

	.card {
		inline-size: 100%;
		max-inline-size: 480px;
		padding: 12px clamp(12px, 6vw - 7px, 24px) 28px;
		border-radius: var(--shape-card);
		background:
			radial-gradient(ellipse 75% 48% at 50% 0%, color-mix(in srgb, var(--md-primary) 8%, transparent), transparent),
			var(--md-surface-container-low);
		border: 1px solid color-mix(in srgb, var(--md-outline-variant) 70%, transparent);
		box-shadow:
			0 2px 6px rgb(0 0 0 / 0.06),
			0 16px 48px rgb(0 0 0 / 0.1);
		animation: rise var(--dur-spatial) var(--ease-emphasized-decel) both;
	}

	.bar {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 8px;
		min-block-size: 48px;
		padding-inline: 4px;
		margin-block-end: clamp(16px, 5vw, 28px);
	}

	.brand {
		display: inline-flex;
		align-items: center;
		gap: 8px;
		min-block-size: 48px;
		border-radius: 12px;
	}

	.brand-name {
		overflow-wrap: anywhere;
		font-size: 0.9375rem;
		font-weight: 700;
		font-stretch: 92%;
		letter-spacing: -0.005em;
	}

	.bar-actions {
		display: inline-flex;
		align-items: center;
		gap: 16px;
	}

	.hero {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 20px;
		text-align: center;
	}

	.emblem {
		position: relative;
		isolation: isolate;
		display: grid;
		place-items: center;
		inline-size: 80px;
		block-size: 80px;
		border-radius: var(--shape-cover);
		color: var(--md-on-primary-container);
		animation: pop var(--dur-spatial) var(--ease-spatial) 80ms both;
	}

	.emblem::before,
	.emblem::after {
		content: '';
		position: absolute;
		inset: 0;
		z-index: -1;
		border-radius: inherit;
	}

	.emblem::before {
		background: var(--md-secondary-container);
		transform: rotate(-15deg) scale(1.09);
	}

	.emblem::after {
		background: var(--md-primary-container);
		box-shadow: inset 0 1px 0 color-mix(in srgb, currentColor 32%, transparent);
	}

	.title {
		font-size: clamp(1.625rem, 6.8vw, 2rem);
		font-weight: 760;
		font-stretch: 90%;
		line-height: 1.15;
		letter-spacing: -0.02em;
		text-wrap: balance;
		overflow-wrap: anywhere;
	}

	.code-box {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 12px;
		inline-size: 100%;
		padding: 14px clamp(8px, 5vw - 8px, 16px) 18px;
		border-radius: var(--shape-row);
		background: color-mix(in srgb, var(--md-primary) 6%, var(--md-surface-container));
	}

	.code-label {
		font-size: 0.875rem;
		font-weight: 600;
		color: var(--md-on-surface-variant);
	}

	.code-row {
		display: grid;
		inline-size: 100%;
		grid-template-columns: minmax(0, 1fr) 40px;
		align-items: center;
		gap: clamp(10px, 3.5vw, 16px);
	}

	.code-value,
	.digit-group {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: clamp(10px, 3vw, 16px);
	}

	.digit-group {
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: clamp(3px, 1.2vw, 6px);
	}

	.digit {
		display: grid;
		place-items: center;
		min-block-size: clamp(46px, 13vw, 68px);
		border-radius: clamp(8px, 3vw, 14px);
		font-size: clamp(24px, 8vw, 40px);
		font-weight: 760;
		line-height: 1;
		font-variant-numeric: tabular-nums;
		color: var(--md-on-surface);
		background: color-mix(in srgb, var(--md-on-primary-container) 22%, var(--md-surface));
		box-shadow:
			inset 0 1px 0 color-mix(in srgb, var(--md-primary) 18%, transparent),
			0 2px 0 color-mix(in srgb, var(--md-primary-container) 25%, transparent);
	}

	.copy-btn {
		background: var(--md-secondary-container);
		color: var(--md-on-secondary-container);
	}

	.copy-btn.copied {
		background: var(--md-primary-container);
		color: var(--md-on-primary-container);
		border-radius: 14px;
	}

	.code-label.copied {
		color: var(--md-primary);
	}

	.cta {
		--cta-fill: var(--md-primary);
		--cta-ink: var(--md-on-primary);
		inline-size: 100%;
		min-block-size: 56px;
		padding: 8px 12px;
		border-radius: var(--shape-full);
		box-shadow: 0 3px 8px color-mix(in srgb, var(--md-primary) 22%, transparent);
		font-size: 1rem;
		font-weight: 650;
		white-space: normal;
		overflow-wrap: anywhere;
		transition:
			transform var(--dur-spatial-fast) var(--ease-spatial-fast),
			border-radius var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	.cta :global(.logo) {
		--md-primary: var(--cta-ink);
		--md-on-primary: var(--cta-fill);
	}

	@media (hover: hover) {
		.cta:hover:not(:active) {
			transform: translateY(-2px);
		}
	}

	.cta:active {
		border-radius: 16px;
	}

	.hint {
		max-inline-size: 40ch;
		font-size: 0.875rem;
		line-height: 1.6;
		color: var(--md-on-surface-variant);
		text-wrap: balance;
	}

	.fallback {
		padding: 12px 16px;
		border-radius: var(--shape-row);
		background: var(--md-surface-container-high);
	}

	.invalid {
		color: var(--md-tertiary);
		background: color-mix(in srgb, var(--md-tertiary) 8%, var(--md-surface-container));
	}

	.hint-code {
		display: inline-block;
		padding-inline: 8px;
		border-radius: 8px;
		background: var(--md-surface-container-highest);
		color: var(--md-on-surface);
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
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
			transform: scale(0.7) rotate(-8deg);
		}
		to {
			transform: none;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.card,
		.emblem {
			animation: none;
		}

		.cta:hover:not(:active),
		.cta:active,
		.copy-btn:active {
			transform: none;
		}
	}
</style>
