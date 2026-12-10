import type { ServiceKey } from './types.js';

export interface ServiceMeta {
	key: ServiceKey;
	name: string;
	shortName: string;
	brandColor: string;
	tier: 'primary' | 'bottom';
	hosts: readonly string[];
}

export const SERVICES: readonly ServiceMeta[] = [
	{
		key: 'spotify',
		name: 'Spotify',
		shortName: 'Spotify',
		brandColor: '#1DB954',
		tier: 'primary',
		hosts: ['open.spotify.com', 'play.spotify.com', 'spotify.link']
	},
	{
		key: 'youtube_music',
		name: 'YouTube Music',
		shortName: 'YT Music',
		brandColor: '#FF0033',
		tier: 'primary',
		hosts: ['music.youtube.com', 'www.youtube.com', 'youtube.com', 'm.youtube.com', 'youtu.be']
	},
	{
		key: 'apple_music',
		name: 'Apple Music',
		shortName: 'Apple Music',
		brandColor: '#FA243C',
		tier: 'primary',
		hosts: ['music.apple.com', 'geo.music.apple.com', 'itunes.apple.com']
	},
	{
		key: 'soundcloud',
		name: 'SoundCloud',
		shortName: 'SoundCloud',
		brandColor: '#FF5500',
		tier: 'primary',
		hosts: ['soundcloud.com', 'www.soundcloud.com', 'm.soundcloud.com', 'on.soundcloud.com']
	},
	{
		key: 'deezer',
		name: 'Deezer',
		shortName: 'Deezer',
		brandColor: '#A238FF',
		tier: 'primary',
		hosts: ['www.deezer.com', 'deezer.com', 'deezer.page.link']
	},
	{
		key: 'yandex_music',
		name: 'Яндекс Музыка',
		shortName: 'Яндекс',
		brandColor: '#FFCC00',
		tier: 'bottom',
		hosts: ['music.yandex.ru', 'music.yandex.com', 'music.yandex.by', 'music.yandex.kz']
	},
	{
		key: 'vk_music',
		name: 'VK Музыка',
		shortName: 'VK Музыка',
		brandColor: '#0077FF',
		tier: 'bottom',
		hosts: ['vk.com', 'm.vk.com', 'music.vk.com', 'share.boom.ru', 'boom.ru']
	}
] as const;

export const SERVICE_MAP: Record<ServiceKey, ServiceMeta> = Object.fromEntries(
	SERVICES.map((s) => [s.key, s])
) as Record<ServiceKey, ServiceMeta>;

export function pickAppOpenUrl(cardOpenUrl?: string): string | null {
	if (cardOpenUrl) {
		return `nikgob://open?url=${encodeURIComponent(cardOpenUrl)}`;
	}
	return null;
}
