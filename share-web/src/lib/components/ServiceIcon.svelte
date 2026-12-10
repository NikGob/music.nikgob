<script lang="ts">
	import type { ServiceKey } from '$lib/types';

	let { service, size = 26 }: { service: ServiceKey; size?: number } = $props();

	const uid = $props.id();
</script>

<span class="tile" style:--tile-size="{size + 16}px">
	<svg viewBox="0 0 24 24" width={size} height={size} aria-hidden="true" focusable="false">
		{#if service === 'spotify'}
			<circle cx="12" cy="12" r="12" fill="#1ED760" />
			<path
				fill="#000"
				d="M17.521 17.34c-.24.359-.66.48-1.021.24-2.82-1.74-6.36-2.101-10.561-1.141-.418.122-.779-.179-.899-.539-.12-.421.18-.78.54-.9 4.56-1.021 8.52-.6 11.64 1.32.42.18.479.659.301 1.02zm1.44-3.3c-.301.42-.841.6-1.262.3-3.239-1.98-8.159-2.58-11.939-1.38-.479.12-1.02-.12-1.14-.6-.12-.48.12-1.021.6-1.141C9.6 9.9 15 10.561 18.72 12.84c.361.181.54.78.241 1.2zm.12-3.36C15.24 8.4 8.82 8.16 5.16 9.301c-.6.179-1.2-.181-1.38-.721-.18-.601.18-1.2.72-1.381 4.26-1.26 11.28-1.02 15.721 1.621.539.3.719 1.02.419 1.56-.299.421-1.02.599-1.559.3z"
			/>
		{:else if service === 'youtube_music'}
			<circle cx="12" cy="12" r="12" fill="#FF0000" />
			<circle cx="12" cy="12" r="6.666" fill="none" stroke="#FFF" stroke-width=".876" />
			<path fill="#FFF" d="M9.684 8.46v7.08L15.816 12z" />
		{:else if service === 'apple_music'}
			<defs>
				<linearGradient id="am-{uid}" x1="12" y1="0" x2="12" y2="24" gradientUnits="userSpaceOnUse">
					<stop offset="0" stop-color="#FA5C73" />
					<stop offset="1" stop-color="#FA233B" />
				</linearGradient>
			</defs>
			<rect width="24" height="24" rx="5.6" fill="url(#am-{uid})" />
			<path
				fill="#FFF"
				d="M16.9 5.1 9.9 6.6c-.4.1-.7.4-.7.8v8.1a2.6 2.6 0 0 0-1.3-.3c-1.5 0-2.6.9-2.6 2s1.1 1.9 2.4 1.9c1.5 0 2.6-1 2.6-2.4V9.6l5.6-1.2v5.6a2.6 2.6 0 0 0-1.3-.3c-1.5 0-2.6.9-2.6 2s1.1 1.9 2.4 1.9c1.5 0 2.6-1 2.6-2.4V5.8c0-.5-.4-.8-.9-.7z"
			/>
		{:else if service === 'soundcloud'}
			<g fill="#FF5500">
				<path
					d="M24 14.165c-.052 1.796-1.612 3.169-3.4 3.169h-8.18a.68.68 0 0 1-.675-.683V7.862a.747.747 0 0 1 .452-.724s.75-.513 2.333-.513a5.364 5.364 0 0 1 2.763.755 5.433 5.433 0 0 1 2.57 3.54c.282-.08.574-.121.868-.12.884 0 1.73.358 2.347.992s.948 1.49.922 2.373z"
				/>
				<rect x="9.99" y="8.3" width="0.86" height="9.03" rx="0.43" />
				<rect x="8.39" y="9.2" width="0.86" height="8.13" rx="0.43" />
				<rect x="6.79" y="10.05" width="0.86" height="7.28" rx="0.43" />
				<rect x="5.19" y="10.95" width="0.86" height="6.38" rx="0.43" />
				<rect x="3.59" y="11.9" width="0.86" height="5.43" rx="0.43" />
				<rect x="1.99" y="13" width="0.86" height="4.33" rx="0.43" />
				<rect x="0.39" y="14.3" width="0.86" height="3.03" rx="0.43" />
			</g>
		{:else if service === 'deezer'}
			<g fill="#A238FF">
				<rect x="0.6" y="18.75" width="3.8" height="3" rx="0.7" />
				<rect x="5.28" y="18.75" width="3.8" height="3" rx="0.7" />
				<rect x="5.28" y="14.85" width="3.8" height="3" rx="0.7" />
				<rect x="9.96" y="18.75" width="3.8" height="3" rx="0.7" />
				<rect x="9.96" y="14.85" width="3.8" height="3" rx="0.7" />
				<rect x="9.96" y="10.95" width="3.8" height="3" rx="0.7" />
				<rect x="14.64" y="18.75" width="3.8" height="3" rx="0.7" />
				<rect x="14.64" y="14.85" width="3.8" height="3" rx="0.7" />
				<rect x="14.64" y="10.95" width="3.8" height="3" rx="0.7" />
				<rect x="14.64" y="7.05" width="3.8" height="3" rx="0.7" />
				<rect x="19.32" y="18.75" width="3.8" height="3" rx="0.7" />
				<rect x="19.32" y="14.85" width="3.8" height="3" rx="0.7" />
				<rect x="19.32" y="10.95" width="3.8" height="3" rx="0.7" />
				<rect x="19.32" y="7.05" width="3.8" height="3" rx="0.7" />
				<rect x="19.32" y="3.15" width="3.8" height="3" rx="0.7" />
			</g>
		{:else if service === 'yandex_music'}
			<rect width="24" height="24" rx="6" fill="#141414" />
			<g transform="translate(2.5 2.5) scale(0.8636)">
				<path
					fill="#FFBC0D"
					d="M21.79,8.39l-.09-.43-3.63-.63,2.11-2.85-.25-.27-3.1,1.49.39-3.95-.32-.18-1.89,3.19L12.91,0h-.37l.5,4.6L7.71.33l-.45.13,4.11,5.16L3.24,2.91l-.37.41,7.26,4.13L.11,8.29l-.11.62,10.41,1.13L1.73,17.22l.37.5,10.33-5.62-2.05,9.9h.63l3.96-9.31,2.41,7.29.43-.33-.99-7.41,3.76,4.27.25-.39-2.88-5.29,4.02,1.49.04-.45-3.6-2.66,3.4-.82Z"
				/>
			</g>
		{:else if service === 'vk_music'}
			<g transform="translate(-0.11 0) scale(0.24)">
				<path
					fill-rule="evenodd"
					clip-rule="evenodd"
					fill="#0077FF"
					d="M7.482 7.029C.663 13.849.459 24.7.453 46 19.541 46 31.459 37.805 41.913 30.616 50.079 25.001 57.352 20 66.453 20c13.545 0 25.373 9.577 31.644 14.655.884.716 1.658 1.343 2.311 1.841-.198-15.186-1.263-23.745-6.984-29.466C86.394 0 75.08 0 52.453 0h-4C25.826 0 14.512 0 7.482 7.029Z"
				/>
				<path
					fill-rule="evenodd"
					clip-rule="evenodd"
					fill="#F45FFF"
					d="M.453 46C19.541 46 31.459 37.805 41.913 30.616 50.079 25.001 57.352 20 66.453 20c13.545 0 25.373 9.577 31.644 14.655.884.716 1.658 1.343 2.311 1.841.045 3.473.045 7.293.045 11.504v4c0 22.627 0 33.941-7.029 40.971C86.705 99.689 76.074 99.986 55.392 100H45.514C24.832 99.986 14.201 99.689 7.483 92.971.453 85.941.453 74.627.453 52v-4c0-.677 0-1.344 0-2Z"
				/>
				<rect x="13.95" y="53" width="9" height="14" rx="4.5" fill="#FFF" />
				<rect x="29.95" y="53" width="9" height="14" rx="4.5" fill="#FFF" />
				<rect x="45.95" y="46.5" width="9" height="27" rx="4.5" fill="#FFF" />
				<rect x="61.95" y="35" width="9" height="50" rx="4.5" fill="#FFF" />
				<rect x="77.95" y="46.5" width="9" height="27" rx="4.5" fill="#FFF" />
			</g>
		{/if}
	</svg>
</span>

<style>
	.tile {
		display: grid;
		place-items: center;
		flex: none;
		inline-size: var(--tile-size);
		block-size: var(--tile-size);
		border-radius: 14px;
		background: var(--md-surface-container-highest);
		transition: border-radius var(--dur-spatial-fast) var(--ease-spatial-fast);
	}

	svg {
		display: block;
	}
</style>
