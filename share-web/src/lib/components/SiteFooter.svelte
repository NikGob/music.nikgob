<script lang="ts">
	import { useLocale } from '$lib/locale.svelte';
	import GithubMark from './GithubMark.svelte';
	import NikGobMark from './NikGobMark.svelte';
	import { GITHUB_URL } from './theme';

	const i18n = useLocale();
</script>

<footer class="site-footer" aria-label={i18n.t.footerAria}>
	<div class="pill-bar">
		<a
			class="footer-item state press"
			href="https://nikgob.com"
			target="_blank"
			rel="noopener noreferrer"
		>
			<NikGobMark size={24} />
			<span>Made by NikGob</span>
		</a>
		<span class="sep" aria-hidden="true"></span>
		<a
			class="footer-item state press"
			href={GITHUB_URL}
			target="_blank"
			rel="noopener noreferrer"
			aria-label={i18n.t.footerGithubAria}
		>
			<GithubMark size={16} />
			<span>GitHub</span>
		</a>
	</div>
</footer>

<style>
	.site-footer {
		display: flex;
		justify-content: flex-end;
		inline-size: 100%;
		padding: 0 calc(16px + var(--safe-right)) calc(16px + var(--safe-bottom)) calc(16px + var(--safe-left));
		pointer-events: none;
	}

	.pill-bar {
		display: inline-flex;
		align-items: center;
		gap: 2px;
		padding: 4px;
		border-radius: var(--shape-full);
		background: var(--md-surface-container-low);
		border: 1px solid color-mix(in srgb, var(--md-outline-variant) 55%, transparent);
		pointer-events: auto;
	}

	.footer-item {
		display: inline-flex;
		align-items: center;
		gap: 7px;
		min-block-size: 34px;
		padding: 0 12px 0 8px;
		border-radius: var(--shape-full);
		color: var(--md-on-surface-variant);
		font-size: 0.8125rem;
		font-weight: 560;
		letter-spacing: 0.01em;
		transition: color var(--dur-effects) var(--ease-effects);
	}

	.footer-item:last-child {
		padding-inline: 11px;
	}

	.footer-item:hover {
		color: var(--md-on-surface);
	}

	.sep {
		inline-size: 1px;
		block-size: 16px;
		background: color-mix(in srgb, var(--md-outline-variant) 70%, transparent);
	}

	@media (min-width: 900px) {
		.site-footer {
			position: fixed;
			inset-inline-end: calc(18px + var(--safe-right));
			inset-block-end: calc(16px + var(--safe-bottom));
			inline-size: auto;
			padding: 0;
			z-index: 20;
		}
	}
</style>
