<script lang="ts">
	import { slide } from 'svelte/transition';
	import { prefersReducedMotion } from 'svelte/motion';
	import { useLocale } from '$lib/locale.svelte';
	import { formatDuration, kindRoutePrefix, SERVICES } from '$lib/services';
	import type { ServiceLinks, ShareCard } from '$lib/types';
	import Icon from './Icon.svelte';
	import { sameName } from './theme';

	let { card }: { card: ShareCard } = $props();
	const i18n = useLocale();

	const listId = $props.id();

	let open = $state(false);
	let pending = $state<number | null>(null);

	const prefix = $derived(kindRoutePrefix(card.kind));
	const isPlaylist = $derived(card.kind === 'playlist');

	function directLink(links?: ServiceLinks): string | null {
		if (!links) return null;
		for (const svc of SERVICES) {
			const url = links[svc.key];
			if (url) return url;
		}
		return null;
	}

	function showArtist(artist: string): boolean {
		if (!artist.trim()) return false;
		return card.kind === 'playlist' || !sameName(artist, card.artist);
	}

	function onTrackClick(event: MouseEvent, index: number) {
		if (pending !== null) {
			event.preventDefault();
			return;
		}
		const plain =
			event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey;
		if (plain) pending = index;
	}
</script>

<!-- back/forward cache restores the page as it was: drop the spinner -->
<svelte:window onpageshow={() => (pending = null)} />

<div class="tracks">
	<button
		type="button"
		class="toggle state press"
		aria-expanded={open}
		aria-controls={listId}
		onclick={() => (open = !open)}
	>
		<span class="toggle-label">
			{i18n.t.showAllTracks} <span class="count">({card.tracks.length})</span>
		</span>
		<span class={['chevron', { open }]}><Icon name="expand" size={22} /></span>
	</button>

	{#if open}
		<ol
			id={listId}
			class="list"
			transition:slide={{ duration: prefersReducedMotion.current ? 0 : 380, axis: 'y' }}
		>
			{#each card.tracks as track (track.index)}
				{@const duration = formatDuration(track.duration_ms)}
				{@const busy = pending === track.index}
				{@const externalHref = isPlaylist ? directLink(track.links) : null}
				<li>
					{#if isPlaylist}
						{#if externalHref}
							<a
								class="track state"
								href={externalHref}
								target="_blank"
								rel="noopener noreferrer"
							>
								<span class="num">{track.index}</span>
								<span class="text">
									<span class="title" dir="auto">{track.title}</span>
									{#if showArtist(track.artist)}
										<span class="artist" dir="auto">{track.artist}</span>
									{/if}
								</span>
								{#if duration}
									<span class="time">{duration}</span>
								{/if}
								<span class="end">
									<Icon name="chevron" size={20} />
								</span>
							</a>
						{:else}
							<div class="track track-static">
								<span class="num">{track.index}</span>
								<span class="text">
									<span class="title" dir="auto">{track.title}</span>
									{#if showArtist(track.artist)}
										<span class="artist" dir="auto">{track.artist}</span>
									{/if}
								</span>
								{#if duration}
									<span class="time">{duration}</span>
								{/if}
							</div>
						{/if}
					{:else}
						<a
							class={['track', 'state', { busy }]}
							href="/{prefix}/{card.id}/track/{track.index}"
							data-sveltekit-preload-data="off"
							data-sveltekit-reload
							aria-busy={busy}
							onclick={(e) => onTrackClick(e, track.index)}
						>
							<span class="num">{track.index}</span>
							<span class="text">
								<span class="title" dir="auto">{track.title}</span>
								{#if showArtist(track.artist)}
									<span class="artist" dir="auto">{track.artist}</span>
								{/if}
							</span>
							{#if duration}
								<span class="time">{duration}</span>
							{/if}
							<span class="end">
								{#if busy}
									<span class="spinner keep-motion" role="progressbar" aria-label={i18n.t.loadingAria}></span>
								{:else}
									<Icon name="chevron" size={20} />
								{/if}
							</span>
						</a>
					{/if}
				</li>
			{/each}
		</ol>
	{/if}
</div>

<style>
	.tracks {
		display: flex;
		flex-direction: column;
		gap: 8px;
	}

	.toggle {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 12px;
		inline-size: 100%;
		min-block-size: 56px;
		padding: 0 14px 0 22px;
		border-radius: var(--shape-full);
		background: var(--md-secondary-container);
		color: var(--md-on-secondary-container);
		font-size: 0.9375rem;
		font-weight: 620;
		text-align: start;
	}

	.count {
		font-weight: 500;
		opacity: 0.78;
		font-variant-numeric: tabular-nums;
	}

	.chevron {
		display: grid;
		place-items: center;
		transition: transform var(--dur-spatial) var(--ease-spatial);
	}

	.chevron.open {
		transform: rotate(180deg);
	}

	.list {
		margin: 0;
		padding: 6px;
		list-style: none;
		border-radius: 24px;
		background: var(--md-surface-container);
		overflow: hidden;
	}

	.track {
		display: flex;
		align-items: center;
		gap: 12px;
		min-block-size: 56px;
		padding: 8px 10px 8px 6px;
		border-radius: 16px;
		color: var(--md-on-surface);
		transition: background-color var(--dur-effects) var(--ease-effects);
	}

	.track.busy {
		background: var(--md-secondary-container);
		color: var(--md-on-secondary-container);
	}

	.track-static {
		cursor: default;
		padding-inline-end: 14px;
	}

	.num {
		flex: none;
		inline-size: 28px;
		text-align: center;
		color: var(--md-on-surface-variant);
		font-size: 0.875rem;
		font-weight: 560;
		font-variant-numeric: tabular-nums;
	}

	.text {
		flex: 1;
		min-inline-size: 0;
		display: flex;
		flex-direction: column;
	}

	.title,
	.artist {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.title {
		font-size: 0.9375rem;
		font-weight: 560;
		line-height: 1.35;
	}

	.artist {
		font-size: 0.8125rem;
		color: var(--md-on-surface-variant);
		line-height: 1.35;
	}

	.busy .num,
	.busy .artist,
	.busy .time {
		color: inherit;
	}

	.time {
		flex: none;
		color: var(--md-on-surface-variant);
		font-size: 0.8125rem;
		font-variant-numeric: tabular-nums;
	}

	.end {
		flex: none;
		display: grid;
		place-items: center;
		inline-size: 24px;
		block-size: 24px;
		color: var(--md-on-surface-variant);
	}

	.busy .end {
		color: var(--md-primary);
	}

	.spinner {
		inline-size: 20px;
		block-size: 20px;
		border-radius: 50%;
		border: 2.5px solid color-mix(in srgb, currentColor 22%, transparent);
		border-block-start-color: currentColor;
		animation: spin 760ms linear infinite;
	}

	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
</style>
