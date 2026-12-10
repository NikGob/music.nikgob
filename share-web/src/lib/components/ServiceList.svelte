<script lang="ts">
	import { SERVICES, type ServiceMeta } from '$lib/services';
	import type { ServiceLinks } from '$lib/types';
	import Logo from './Logo.svelte';
	import ServiceIcon from './ServiceIcon.svelte';
	import { isSearchLink } from './theme';

	let {
		links,
		openAppUrl,
		onappmiss
	}: {
		links: ServiceLinks;
		openAppUrl: string | null;
		onappmiss: () => void;
	} = $props();

	interface Row {
		meta: ServiceMeta;
		href: string;
		search: boolean;
	}

	function rowsOf(tier: ServiceMeta['tier']): Row[] {
		const rows: Row[] = [];
		for (const meta of SERVICES) {
			if (meta.tier !== tier) continue;
			const href = links[meta.key];
			if (!href) continue;
			rows.push({ meta, href, search: meta.key === 'vk_music' && isSearchLink(href) });
		}
		return rows;
	}

	const primary = $derived(rowsOf('primary'));
	const bottom = $derived(rowsOf('bottom'));

	// A custom scheme fails silently when the app is not installed: if the page
	// still has focus a moment later, offer the download.
	function openApp() {
		let left = false;
		const markLeft = () => (left = true);
		const onVisibility = () => {
			if (document.visibilityState === 'hidden') left = true;
		};
		window.addEventListener('blur', markLeft, { once: true });
		window.addEventListener('pagehide', markLeft, { once: true });
		document.addEventListener('visibilitychange', onVisibility);
		setTimeout(() => {
			window.removeEventListener('blur', markLeft);
			window.removeEventListener('pagehide', markLeft);
			document.removeEventListener('visibilitychange', onVisibility);
			if (!left && document.visibilityState === 'visible' && document.hasFocus()) onappmiss();
		}, 2400);
	}
</script>

{#snippet serviceRow(row: Row)}
	<li>
		<a class="row state press" href={row.href} target="_blank" rel="noopener noreferrer">
			<ServiceIcon service={row.meta.key} />
			<span class="name">{row.meta.name}</span>
			<span class="pill">{row.search ? 'Найти' : 'Слушать'}</span>
		</a>
	</li>
{/snippet}

<div class="services">
	{#if openAppUrl}
		<a class="row app state press" href={openAppUrl} onclick={openApp}>
			<span class="app-tile">
				<Logo size={30} />
			</span>
			<span class="name app-name">music.nikgob</span>
			<span class="pill app-pill">Открыть</span>
		</a>
	{/if}

	{#if primary.length > 0}
		<ul class="list" aria-label="Стриминговые сервисы">
			{#each primary as row (row.meta.key)}
				{@render serviceRow(row)}
			{/each}
		</ul>
	{/if}

	{#if bottom.length > 0}
		{#if primary.length > 0}
			<hr class="divider" />
		{/if}
		<ul class="list" aria-label="Другие сервисы">
			{#each bottom as row (row.meta.key)}
				{@render serviceRow(row)}
			{/each}
		</ul>
	{/if}
</div>

<style>
	.services {
		display: flex;
		flex-direction: column;
		gap: 12px;
	}

	.app {
		border-radius: var(--shape-row);
		background: var(--md-surface-container-high);
		border: 1px solid color-mix(in srgb, var(--md-primary) 26%, var(--md-outline-variant));
	}

	.app-tile {
		display: grid;
		place-items: center;
		flex: none;
		inline-size: 42px;
		block-size: 42px;
		border-radius: 14px;
		background: var(--md-surface-container-highest);
		transition: border-radius var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	.app-name {
		font-weight: 660;
	}

	.app-pill {
		background: var(--md-primary);
		color: var(--md-on-primary);
	}

	@media (hover: hover) {
		.app:hover .app-tile {
			border-radius: 50%;
		}
	}

	.list {
		display: flex;
		flex-direction: column;
		gap: 4px;
		margin: 0;
		padding: 0;
		list-style: none;
	}

	/* segmented M3E list: larger outer corners, tight inner ones */
	.list li:first-child .row {
		border-start-start-radius: var(--shape-row);
		border-start-end-radius: var(--shape-row);
	}

	.list li:last-child .row {
		border-end-start-radius: var(--shape-row);
		border-end-end-radius: var(--shape-row);
	}

	.row {
		display: flex;
		align-items: center;
		gap: 14px;
		min-block-size: 64px;
		padding: 8px 10px 8px 10px;
		border-radius: 8px;
		background: var(--md-surface-container);
		color: var(--md-on-surface);
		transition:
			transform var(--dur-spatial-fast) var(--ease-spatial-fast),
			border-radius var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	.row:active {
		border-radius: var(--shape-row);
	}

	.name {
		flex: 1;
		min-inline-size: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 1rem;
		font-weight: 560;
	}

	.pill {
		flex: none;
		display: inline-flex;
		align-items: center;
		min-block-size: 36px;
		padding: 0 16px;
		border-radius: var(--shape-full);
		background: var(--md-secondary-container);
		color: var(--md-on-secondary-container);
		font-size: 0.875rem;
		font-weight: 620;
		letter-spacing: 0.01em;
		transition:
			background-color var(--dur-effects) var(--ease-effects),
			color var(--dur-effects) var(--ease-effects),
			padding var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	@media (hover: hover) {
		.row:hover .pill {
			background: var(--md-primary);
			color: var(--md-on-primary);
			padding-inline: 20px;
		}

		.row:hover :global(.tile) {
			border-radius: 50%;
		}
	}

	.divider {
		block-size: 1px;
		margin: 6px 16px;
		border: 0;
		background: var(--md-outline-variant);
	}
</style>
