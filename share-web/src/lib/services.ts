import type { CardKind, ServiceKey } from './types';

export interface ServiceMeta {
	key: ServiceKey;
	name: string;
	shortName: string;
	brandColor: string;
	tier: 'primary' | 'bottom';
}

export const SERVICES: readonly ServiceMeta[] = [
	{ key: 'spotify', name: 'Spotify', shortName: 'Spotify', brandColor: '#1DB954', tier: 'primary' },
	{ key: 'youtube_music', name: 'YouTube Music', shortName: 'YT Music', brandColor: '#FF0033', tier: 'primary' },
	{ key: 'apple_music', name: 'Apple Music', shortName: 'Apple Music', brandColor: '#FA243C', tier: 'primary' },
	{ key: 'soundcloud', name: 'SoundCloud', shortName: 'SoundCloud', brandColor: '#FF5500', tier: 'primary' },
	{ key: 'deezer', name: 'Deezer', shortName: 'Deezer', brandColor: '#A238FF', tier: 'primary' },
	{ key: 'yandex_music', name: 'Яндекс Музыка', shortName: 'Яндекс', brandColor: '#FFCC00', tier: 'bottom' },
	{ key: 'vk_music', name: 'VK Музыка', shortName: 'VK Музыка', brandColor: '#0077FF', tier: 'bottom' }
] as const;

export function kindRoutePrefix(kind: CardKind): 't' | 'a' | 'p' {
	switch (kind) {
		case 'track':
			return 't';
		case 'album':
			return 'a';
		case 'playlist':
			return 'p';
	}
}

export function formatDuration(ms: number | null | undefined): string {
	if (!ms || !Number.isFinite(ms) || ms <= 0) return '';
	const totalSec = Math.floor(ms / 1000);
	const h = Math.floor(totalSec / 3600);
	const m = Math.floor((totalSec % 3600) / 60);
	const s = totalSec % 60;
	if (h > 0) {
		return `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
	}
	return `${m}:${String(s).padStart(2, '0')}`;
}
