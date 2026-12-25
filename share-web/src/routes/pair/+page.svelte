<script lang="ts">
	import { onMount } from 'svelte';
	import Icon from '$lib/components/Icon.svelte';
	import LangToggle from '$lib/components/LangToggle.svelte';
	import Logo from '$lib/components/Logo.svelte';
	import NikGobMark from '$lib/components/NikGobMark.svelte';
	import Snackbar, { type Toast } from '$lib/components/Snackbar.svelte';
	import ThemeToggle from '$lib/components/ThemeToggle.svelte';
	import { useLocale } from '$lib/locale.svelte';
	import {
		buildAndroidPairIntent,
		buildMeshPairDeepLink,
		isAndroidUserAgent,
		parseMeshTicket,
		type ParsedMeshTicket
	} from '$lib/mesh-pair';

	const i18n = useLocale();
	let parsed = $state<ParsedMeshTicket | null>(null);
	let hasTicket = $state(false);
	const deepLink = $derived(buildMeshPairDeepLink(parsed?.ticket));
	// Chrome on Android hands a link to the installed app reliably only from an
	// intent URI tapped by the user (sideloaded builds and App Links that are not
	// verified yet land here). Without the app it falls back to the releases page,
	// which never sees the ticket. Other platforms keep the nikgob:// link.
	const isAndroid = isAndroidUserAgent(
		typeof navigator !== 'undefined' ? navigator.userAgent : undefined
	);
	const openHref = $derived(isAndroid ? buildAndroidPairIntent(parsed?.ticket) : deepLink);
	const isJoin = $derived(parsed?.kind === 'join');
	const title = $derived(
		!parsed ? i18n.t.pairTitle : isJoin ? i18n.t.pairJoinTitle : i18n.t.pairInviteTitle
	);
	const subtitle = $derived(isJoin ? i18n.t.pairJoinSubtitle : i18n.t.pairInviteSubtitle);
	const copyLabel = $derived(isJoin ? i18n.t.pairCopyCode : i18n.t.pairCopyInvitation);
	const copyFailed = $derived(isJoin ? i18n.t.pairCopyCodeFailed : i18n.t.pairCopyFailed);
	const privacyHint = $derived(isJoin ? i18n.t.pairJoinPrivacyHint : i18n.t.pairPrivacyHint);

	let toast = $state<Toast | null>(null);
	let toastSeq = 0;
	let copied = $state(false);
	let copyAttempt = 0;
	let copyReset: ReturnType<typeof setTimeout> | undefined;
	let launchTimer: ReturnType<typeof setTimeout> | undefined;

	function notify(text: string): void {
		toast = { id: ++toastSeq, text };
	}

	function onOpen(): void {
		clearTimeout(launchTimer);
		notify(i18n.t.pairOpeningToast);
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

	async function copyTicket(): Promise<void> {
		if (!parsed) return;
		const { ticket } = parsed;
		const attempt = ++copyAttempt;
		let ok = false;
		try {
			if (navigator.clipboard && window.isSecureContext) {
				await navigator.clipboard.writeText(ticket);
				ok = true;
			}
		} catch {
			// A browser may expose the Clipboard API but deny the write.
		}

		// The ticket may have changed while waiting for clipboard permission.
		if (attempt !== copyAttempt) return;
		copied = ok || legacyCopy(ticket);
		notify(copied ? i18n.t.pairCopied : copyFailed);
		clearTimeout(copyReset);
		if (copied) copyReset = setTimeout(() => (copied = false), 1800);
	}

	onMount(() => {
		function cancelPending(): void {
			clearTimeout(launchTimer);
			clearTimeout(copyReset);
			copyAttempt++;
		}

		function consumeCapturedHash(): string {
			const captured = window.__nikgobPairHash;
			if (captured !== undefined) {
				delete window.__nikgobPairHash;
				return captured;
			}
			return '';
		}

		function readTicket(initial = false): void {
			cancelPending();
			const captured = initial ? consumeCapturedHash() : '';
			const raw = window.location.hash || captured;
			try {
				history.replaceState(null, '', window.location.pathname);
			} catch {
				// Pairing still works when the browser blocks history changes.
			}
			parsed = parseMeshTicket(raw);
			hasTicket = Boolean(raw);
			copied = false;
			toast = null;
		}

		const onHashChange = () => readTicket(false);
		readTicket(true);
		window.addEventListener('hashchange', onHashChange);

		// Only the initial ticket can launch automatically, and only off Android:
		// Android must rely on the user-tapped package-restricted intent:// button
		// instead of an automatic nikgob:// redirect that bypasses package pinning.
		const initialDeepLink = deepLink;
		if (initialDeepLink && !isAndroid) {
			launchTimer = setTimeout(() => {
				if (deepLink !== initialDeepLink) return;
				onOpen();
				window.location.href = initialDeepLink;
			}, 120);
		}

		return () => {
			cancelPending();
			window.removeEventListener('hashchange', onHashChange);
		};
	});
</script>

<svelte:head>
	<title>{title} · music.nikgob</title>
	<meta name="description" content={parsed ? subtitle : i18n.t.pairDescription} />
	<meta name="referrer" content="no-referrer" />
	<meta name="robots" content="noindex, nofollow" />
</svelte:head>

<main class="page">
	<section class="card">
		<header class="bar">
			<a class="brand" href="/" data-sveltekit-reload aria-label={i18n.t.brandHomeAria}>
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
				<NikGobMark size={46} />
			</div>
			<div class="intro">
				<h1 class="title">{title}</h1>
				{#if deepLink}
					<p class="subtitle">{subtitle}</p>
				{/if}
			</div>

			{#if deepLink}
				<div class="actions">
					<a class="btn btn-filled state press cta" href={openHref} onclick={onOpen}>
						<Logo size={22} />
						<span>{i18n.t.pairOpenApp}</span>
					</a>
					<button
						type="button"
						class="btn btn-tonal state press secondary-cta"
						onclick={copyTicket}
					>
						<Icon name={copied ? 'check' : 'copy'} size={20} />
						<span>{copied ? i18n.t.pairCopied : copyLabel}</span>
					</button>
				</div>

				<p class="hint">{privacyHint}</p>
			{:else}
				<p class="hint fallback" class:invalid={hasTicket}>
					{hasTicket ? i18n.t.pairInvalidHint : i18n.t.pairEmptyHint}
				</p>
			{/if}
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

	.emblem :global(.nikgob-mark) {
		--md-on-surface: var(--md-on-primary-container);
		--md-surface-container-low: var(--md-primary-container);
	}

	.intro {
		display: grid;
		justify-items: center;
		gap: 8px;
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

	.actions {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 12px;
		inline-size: 100%;
	}

	.btn {
		inline-size: 100%;
		min-inline-size: 0;
		padding: 8px clamp(8px, 5vw - 8px, 12px);
		white-space: normal;
		overflow-wrap: anywhere;
		text-wrap: balance;
		transition:
			transform var(--dur-spatial-fast) var(--ease-spatial-fast),
			border-radius var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	.cta {
		--cta-fill: var(--md-primary);
		--cta-ink: var(--md-on-primary);
		min-block-size: 56px;
		box-shadow: 0 3px 8px color-mix(in srgb, var(--md-primary) 22%, transparent);
		font-size: 1rem;
		font-weight: 650;
	}

	.cta :global(.logo) {
		--md-primary: var(--cta-ink);
		--md-on-primary: var(--cta-fill);
	}

	@media (hover: hover) {
		.btn:hover:not(:active) {
			transform: translateY(-2px);
		}
	}

	.btn:active {
		border-radius: 16px;
	}

	.subtitle,
	.hint {
		max-inline-size: 40ch;
		font-size: 0.875rem;
		line-height: 1.6;
		color: var(--md-on-surface-variant);
		text-wrap: balance;
		overflow-wrap: anywhere;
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

		.btn:hover:not(:active),
		.btn:active {
			transform: none;
		}
	}
</style>
