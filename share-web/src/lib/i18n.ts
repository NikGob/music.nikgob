import type { ServiceMeta } from './services';
import type { CardKind, ShareCard, TrackItem } from './types';

export type Locale = 'ru' | 'en';

export const LOCALES: readonly Locale[] = ['ru', 'en'] as const;
export const LOCALE_COOKIE = 'nikgob-lang';
export const LOCALE_STORAGE_KEY = 'nikgob-lang';

export interface Messages {
	readonly homeDescription: string;
	readonly brandHomeAria: string;
	readonly backAria: string;
	readonly fromAlbum: string;
	readonly fromPlaylist: string;
	readonly copyLink: string;
	readonly linkCopied: string;
	readonly copyFailed: string;
	readonly toggleTheme: string;
	readonly switchLangAria: string;
	readonly langBadge: string;
	readonly whereToListenAria: string;
	readonly streamingServicesAria: string;
	readonly otherServicesAria: string;
	readonly openApp: string;
	readonly listen: string;
	readonly find: string;
	readonly appOpenFailed: string;
	readonly download: string;
	readonly showAllTracks: string;
	readonly loadingAria: string;
	readonly kindTrack: string;
	readonly kindAlbum: string;
	readonly kindPlaylist: string;
	readonly listenOnPrefix: string;
	readonly listenOnMusicNikgob: string;
	readonly footerAria: string;
	readonly footerGithubAria: string;
	readonly errorNotFound: string;
	readonly errorTooManyRequests: string;
	readonly errorGeneric: string;
	readonly errorServiceUnavailable: string;
	readonly errorTooManyRequestsDetail: string;
	readonly errorAlbumNotFound: string;
	readonly errorPlaylistNotFound: string;
	readonly errorTrackNotFound: string;
	readonly errorTrackNotInAlbum: string;
	readonly errorTrackNotInPlaylist: string;
	readonly goHome: string;
	readonly tvTitle: string;
	readonly tvDescription: string;
	readonly tvCodeLabel: string;
	readonly tvOpenApp: string;
	readonly tvOpeningToast: string;
	readonly tvCopyCode: string;
	readonly tvCopyCodeFailed: string;
	readonly tvCodeCopied: string;
	readonly tvManualHintPrefix: string;
	readonly tvNoCodeHint: string;
	readonly tvInvalidCodeHint: string;
	readonly pairTitle: string;
	readonly pairDescription: string;
	readonly pairInviteTitle: string;
	readonly pairInviteSubtitle: string;
	readonly pairJoinTitle: string;
	readonly pairJoinSubtitle: string;
	readonly pairOpenApp: string;
	readonly pairCopyInvitation: string;
	readonly pairCopyCode: string;
	readonly pairCopied: string;
	readonly pairCopyFailed: string;
	readonly pairCopyCodeFailed: string;
	readonly pairOpeningToast: string;
	readonly pairPrivacyHint: string;
	readonly pairJoinPrivacyHint: string;
	readonly pairEmptyHint: string;
	readonly pairInvalidHint: string;
}

export const MESSAGES: Record<Locale, Messages> = {
	ru: {
		homeDescription: 'Делись музыкой между стриминговыми сервисами и открывай в music.nikgob',
		brandHomeAria: 'music.nikgob — главная',
		backAria: 'Назад',
		fromAlbum: 'Из альбома',
		fromPlaylist: 'Из плейлиста',
		copyLink: 'Скопировать ссылку',
		linkCopied: 'Ссылка скопирована',
		copyFailed: 'Не удалось скопировать ссылку',
		toggleTheme: 'Сменить тему',
		switchLangAria: 'Переключить язык на английский',
		langBadge: 'RU',
		whereToListenAria: 'Где слушать',
		streamingServicesAria: 'Стриминговые сервисы',
		otherServicesAria: 'Другие сервисы',
		openApp: 'Открыть',
		listen: 'Слушать',
		find: 'Найти',
		appOpenFailed: 'Не удалось открыть music.nikgob',
		download: 'Скачать',
		showAllTracks: 'Посмотреть все треки',
		loadingAria: 'Загрузка',
		kindTrack: 'Трек',
		kindAlbum: 'Альбом',
		kindPlaylist: 'Плейлист',
		listenOnPrefix: 'слушай в',
		listenOnMusicNikgob: 'слушай в music.nikgob',
		footerAria: 'Ссылки автора и проекта',
		footerGithubAria: 'GitHub проекта music.nikgob',
		errorNotFound: 'Карточка не найдена',
		errorTooManyRequests: 'Слишком много запросов',
		errorGeneric: 'Что-то пошло не так',
		errorServiceUnavailable: 'Сервис временно недоступен, попробуй чуть позже',
		errorTooManyRequestsDetail: 'Слишком много запросов, попробуй чуть позже',
		errorAlbumNotFound: 'Альбом не найден',
		errorPlaylistNotFound: 'Плейлист не найден',
		errorTrackNotFound: 'Трек не найден',
		errorTrackNotInAlbum: 'Трек не найден в альбоме',
		errorTrackNotInPlaylist: 'Трек не найден в плейлисте',
		goHome: 'На главную',
		tvTitle: 'Подключение телевизора',
		tvDescription: 'Подключи телевизор к music.nikgob по коду или QR',
		tvCodeLabel: 'Код подключения',
		tvOpenApp: 'Открыть в music.nikgob',
		tvOpeningToast: 'Открываем music.nikgob…',
		tvCopyCode: 'Скопировать код',
		tvCopyCodeFailed: 'Не удалось скопировать код',
		tvCodeCopied: 'Код скопирован',
		tvManualHintPrefix: 'Открой music.nikgob → Mesh → Добавить устройство → Телевизор и введи код',
		tvNoCodeHint: 'Отсканируй QR-код на экране телевизора или открой music.nikgob → Mesh → Добавить устройство → Телевизор',
		tvInvalidCodeHint: 'Код в ссылке неполный. Отсканируй QR-код на телевизоре ещё раз или введи 6 цифр вручную в music.nikgob.',
		pairTitle: 'Подключение к Mesh',
		pairDescription: 'Подключи устройство к Mesh-сети music.nikgob',
		pairInviteTitle: 'Войти в Mesh-сеть',
		pairInviteSubtitle: 'Открой music.nikgob, чтобы присоединить это устройство к Mesh-сети.',
		pairJoinTitle: 'Добавить устройство в Mesh-сеть',
		pairJoinSubtitle: 'Открой music.nikgob на устройстве из твоей Mesh-сети, чтобы добавить это устройство.',
		pairOpenApp: 'Открыть в music.nikgob',
		pairCopyInvitation: 'Скопировать приглашение',
		pairCopyCode: 'Скопировать код подключения',
		pairCopied: 'Скопировано',
		pairCopyFailed: 'Не удалось скопировать приглашение',
		pairCopyCodeFailed: 'Не удалось скопировать код подключения',
		pairOpeningToast: 'Открываем music.nikgob…',
		pairPrivacyHint: 'Приглашение действует 15 минут. Код остаётся в браузере и не отправляется на сервер.',
		pairJoinPrivacyHint: 'Код подключения действует 15 минут. Он остаётся в браузере и не отправляется на сервер.',
		pairEmptyHint: 'Отсканируй QR-код из раздела Mesh в music.nikgob',
		pairInvalidHint: 'Ссылка подключения повреждена или неполная. Отсканируй QR-код из music.nikgob ещё раз.'
	},
	en: {
		homeDescription: 'Share music across streaming services and open it in music.nikgob',
		brandHomeAria: 'music.nikgob — home',
		backAria: 'Back',
		fromAlbum: 'From album',
		fromPlaylist: 'From playlist',
		copyLink: 'Copy link',
		linkCopied: 'Link copied',
		copyFailed: 'Could not copy link',
		toggleTheme: 'Switch theme',
		switchLangAria: 'Switch language to Russian',
		langBadge: 'EN',
		whereToListenAria: 'Where to listen',
		streamingServicesAria: 'Streaming services',
		otherServicesAria: 'Other services',
		openApp: 'Open',
		listen: 'Listen',
		find: 'Find',
		appOpenFailed: 'Could not open music.nikgob',
		download: 'Download',
		showAllTracks: 'Show all tracks',
		loadingAria: 'Loading',
		kindTrack: 'Track',
		kindAlbum: 'Album',
		kindPlaylist: 'Playlist',
		listenOnPrefix: 'listen on',
		listenOnMusicNikgob: 'listen in music.nikgob',
		footerAria: 'Author and project links',
		footerGithubAria: 'music.nikgob on GitHub',
		errorNotFound: 'Card not found',
		errorTooManyRequests: 'Too many requests',
		errorGeneric: 'Something went wrong',
		errorServiceUnavailable: 'Service temporarily unavailable, please try again later',
		errorTooManyRequestsDetail: 'Too many requests, please try again later',
		errorAlbumNotFound: 'Album not found',
		errorPlaylistNotFound: 'Playlist not found',
		errorTrackNotFound: 'Track not found',
		errorTrackNotInAlbum: 'Track not found in album',
		errorTrackNotInPlaylist: 'Track not found in playlist',
		goHome: 'Go home',
		tvTitle: 'Connect TV',
		tvDescription: 'Connect your TV to music.nikgob using a code or QR',
		tvCodeLabel: 'Pairing code',
		tvOpenApp: 'Open in music.nikgob',
		tvOpeningToast: 'Opening music.nikgob…',
		tvCopyCode: 'Copy code',
		tvCopyCodeFailed: 'Could not copy code',
		tvCodeCopied: 'Code copied',
		tvManualHintPrefix: 'Open music.nikgob → Mesh → Add device → TV and enter code',
		tvNoCodeHint: 'Scan the QR code on your TV screen or open music.nikgob → Mesh → Add device → TV',
		tvInvalidCodeHint: 'The code in this link is incomplete. Scan the QR code on your TV again or enter the 6 digits manually in music.nikgob.',
		pairTitle: 'Pair device',
		pairDescription: 'Pair a device with your music.nikgob Mesh network',
		pairInviteTitle: 'Join a Mesh network',
		pairInviteSubtitle: 'Open music.nikgob to join this device to the Mesh network.',
		pairJoinTitle: 'Add this device to your Mesh network',
		pairJoinSubtitle: 'Open music.nikgob on a device in your Mesh network to add this device.',
		pairOpenApp: 'Open in music.nikgob',
		pairCopyInvitation: 'Copy invitation',
		pairCopyCode: 'Copy pairing code',
		pairCopied: 'Copied',
		pairCopyFailed: 'Could not copy invitation',
		pairCopyCodeFailed: 'Could not copy pairing code',
		pairOpeningToast: 'Opening music.nikgob…',
		pairPrivacyHint: 'This invitation is valid for 15 minutes. It stays in your browser and is never sent to the server.',
		pairJoinPrivacyHint: 'This pairing code is valid for 15 minutes. It stays in your browser and is never sent to the server.',
		pairEmptyHint: 'Scan a Mesh QR code from music.nikgob',
		pairInvalidHint: 'This pairing link is invalid or incomplete. Scan the QR code from music.nikgob again.'
	}
};

export function messagesFor(locale: Locale): Messages {
	return MESSAGES[locale];
}

export function normalizeLocale(raw: string | null | undefined): Locale | null {
	if (!raw) return null;
	const value = raw.trim().toLowerCase();
	if (value === 'ru' || value.startsWith('ru-') || value.startsWith('ru_')) return 'ru';
	if (value === 'en' || value.startsWith('en-') || value.startsWith('en_')) return 'en';
	return null;
}

/**
 * Parses an HTTP `Accept-Language` header (RFC 7231) and returns `'ru'` when
 * Russian outranks English, otherwise `'en'`.
 */
export function parseAcceptLanguage(header: string | null | undefined): Locale {
	if (!header || !header.trim()) return 'en';
	const entries: Array<{ locale: Locale; q: number; index: number }> = [];
	const parts = header.split(',');
	for (let i = 0; i < parts.length; i++) {
		const raw = parts[i].trim();
		if (!raw) continue;
		const segments = raw.split(';').map((s) => s.trim());
		const tag = segments[0];
		let q = 1;
		for (let j = 1; j < segments.length; j++) {
			const param = segments[j].toLowerCase();
			if (param.startsWith('q=')) {
				const parsed = Number.parseFloat(param.slice(2));
				q = Number.isFinite(parsed) ? parsed : 0;
			}
		}
		if (q <= 0) continue;
		const locale = normalizeLocale(tag);
		if (locale) {
			entries.push({ locale, q: Math.min(1, q), index: i });
		}
	}
	if (entries.length === 0) return 'en';
	entries.sort((a, b) => (b.q !== a.q ? b.q - a.q : a.index - b.index));
	return entries[0].locale;
}

export function detectServerLocale(input: {
	queryLang?: string | null;
	cookieLang?: string | null;
	acceptLanguage?: string | null;
}): Locale {
	return (
		normalizeLocale(input.queryLang) ??
		normalizeLocale(input.cookieLang) ??
		parseAcceptLanguage(input.acceptLanguage)
	);
}

export function detectClientLocale(fallback: Locale): Locale {
	try {
		const stored = normalizeLocale(localStorage.getItem(LOCALE_STORAGE_KEY));
		if (stored) return stored;
	} catch {
		/* storage may be unavailable */
	}
	return fallback;
}

export function persistLocale(locale: Locale): void {
	if (typeof document !== 'undefined') {
		document.documentElement.lang = locale;
		try {
			document.cookie = `${LOCALE_COOKIE}=${locale}; Path=/; Max-Age=31536000; SameSite=Lax`;
		} catch {
			/* cookies may be blocked */
		}
	}
	try {
		localStorage.setItem(LOCALE_STORAGE_KEY, locale);
	} catch {
		/* storage may be unavailable */
	}
}

export function pluralRu(n: number, one: string, few: string, many: string): string {
	const mod10 = Math.abs(n) % 10;
	const mod100 = Math.abs(n) % 100;
	if (mod10 === 1 && mod100 !== 11) return one;
	if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return few;
	return many;
}

export function formatTrackCount(n: number, locale: Locale = 'ru'): string {
	if (locale === 'en') {
		return `${n} ${n === 1 ? 'track' : 'tracks'}`;
	}
	return `${n} ${pluralRu(n, 'трек', 'трека', 'треков')}`;
}

export function formatTotalDuration(tracks: readonly TrackItem[], locale: Locale = 'ru'): string {
	let total = 0;
	for (const t of tracks) {
		if (t.duration_ms && Number.isFinite(t.duration_ms) && t.duration_ms > 0) total += t.duration_ms;
	}
	if (total <= 0) return '';
	const minutes = Math.round(total / 60000);
	if (locale === 'en') {
		if (minutes < 60) return `${Math.max(1, minutes)} min`;
		const h = Math.floor(minutes / 60);
		const m = minutes % 60;
		return m > 0 ? `${h} hr ${m} min` : `${h} hr`;
	}
	if (minutes < 60) return `${Math.max(1, minutes)} мин`;
	const h = Math.floor(minutes / 60);
	const m = minutes % 60;
	return m > 0 ? `${h} ч ${m} мин` : `${h} ч`;
}

export function kindLabel(kind: CardKind, locale: Locale = 'ru'): string {
	const t = MESSAGES[locale];
	switch (kind) {
		case 'track':
			return t.kindTrack;
		case 'album':
			return t.kindAlbum;
		case 'playlist':
			return t.kindPlaylist;
	}
}

export function serviceDisplayName(meta: Pick<ServiceMeta, 'key' | 'name'>, locale: Locale): string {
	if (locale === 'en') {
		if (meta.key === 'yandex_music') return 'Yandex Music';
		if (meta.key === 'vk_music') return 'VK Music';
	}
	return meta.name;
}

export function serviceShortDisplayName(
	meta: Pick<ServiceMeta, 'key' | 'shortName'>,
	locale: Locale
): string {
	if (locale === 'en') {
		if (meta.key === 'yandex_music') return 'Yandex';
		if (meta.key === 'vk_music') return 'VK Music';
	}
	return meta.shortName;
}

export function formatParentLabel(
	kind: 'album' | 'playlist',
	title: string,
	locale: Locale
): string {
	const t = MESSAGES[locale];
	const prefix = kind === 'album' ? t.fromAlbum : t.fromPlaylist;
	return locale === 'en' ? `${prefix} “${title}”` : `${prefix} «${title}»`;
}

export function formatCardDescription(
	card: ShareCard,
	services: readonly Pick<ServiceMeta, 'key' | 'shortName'>[],
	locale: Locale
): string {
	const t = MESSAGES[locale];
	const base = kindLabel(card.kind, locale);
	const head =
		card.kind !== 'track' && card.tracks.length > 0
			? `${base} · ${formatTrackCount(card.tracks.length, locale)}`
			: base;
	const available = services
		.filter((s) => Boolean(card.links[s.key]))
		.map((s) => serviceShortDisplayName(s, locale));
	if (available.length === 0) {
		return `${head} — ${t.listenOnMusicNikgob}`;
	}
	return `${head} — ${t.listenOnPrefix} ${available.join(', ')}`;
}
