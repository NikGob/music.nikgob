export type CardKind = 'track' | 'album' | 'playlist';

export type ServiceKey =
	| 'spotify'
	| 'youtube_music'
	| 'apple_music'
	| 'soundcloud'
	| 'deezer'
	| 'yandex_music'
	| 'vk_music';

export type ServiceLinks = Partial<Record<ServiceKey, string>>;

export interface TrackItem {
	index: number;
	title: string;
	artist: string;
	duration_ms?: number | null;
	isrc?: string | null;
	links?: ServiceLinks;
	card_id?: string | null;
}

export interface ShareCard {
	id: string;
	slug: string;
	kind: CardKind;
	title: string;
	artist: string;
	album: string | null;
	duration_ms: number | null;
	isrc: string | null;
	cover_url: string | null;
	seed_argb: number;
	links: ServiceLinks;
	tracks: TrackItem[];
	created_at: number;
	ephemeral?: boolean;
	stateless?: boolean;
	expires_at?: number | null;
}

export interface M3Palette {
	surface: string;
	surfaceDim: string;
	surfaceContainerLowest: string;
	surfaceContainerLow: string;
	surfaceContainer: string;
	surfaceContainerHigh: string;
	surfaceContainerHighest: string;
	onSurface: string;
	onSurfaceVariant: string;
	primary: string;
	onPrimary: string;
	primaryContainer: string;
	onPrimaryContainer: string;
	secondary: string;
	onSecondary: string;
	secondaryContainer: string;
	onSecondaryContainer: string;
	tertiary: string;
	onTertiary: string;
	tertiaryContainer: string;
	onTertiaryContainer: string;
	outline: string;
	outlineVariant: string;
	inverseSurface: string;
	inverseOnSurface: string;
	inversePrimary: string;
}

export interface M3ThemeTokens {
	seedHex: string;
	dark: M3Palette;
	light: M3Palette;
}

export interface ParentBreadcrumb {
	id: string;
	kind: 'album' | 'playlist';
	title: string;
	href: string;
}

export interface CardPageData {
	card: ShareCard;
	canonicalUrl: string;
	openAppUrl: string | null;
	theme: M3ThemeTokens;
	parent: ParentBreadcrumb | null;
	ogDescription: string;
}
