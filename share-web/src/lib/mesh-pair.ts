export const MESH_PAIR_SCHEME = 'nikgob://pair';

export const PAIR_SECURITY_HEADERS: Record<string, string> = {
	'Cache-Control': 'no-store',
	'Referrer-Policy': 'no-referrer',
	'X-Robots-Tag': 'noindex, nofollow',
	'X-Frame-Options': 'DENY',
	'X-Content-Type-Options': 'nosniff'
};

export function buildPairCsp(existingCsp: string | null | undefined, allowInlineStyles = false): string {
	const nonceMatch =
		typeof existingCsp === 'string'
			? /\bscript-src\b[^;]*'(nonce-[A-Za-z0-9+/=_-]+)'/.exec(existingCsp)
			: null;
	const scriptSrc = nonceMatch ? `script-src 'self' '${nonceMatch[1]}'` : "script-src 'self'";
	const styleSrc = allowInlineStyles
		? "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com"
		: "style-src 'self' https://fonts.googleapis.com";
	return [
		"default-src 'none'",
		scriptSrc,
		styleSrc,
		"font-src 'self' https://fonts.gstatic.com",
		"img-src 'self'",
		"connect-src 'none'",
		"base-uri 'none'",
		"form-action 'none'",
		"frame-ancestors 'none'",
		"object-src 'none'"
	].join('; ');
}

export type MeshTicketKind = 'invite' | 'join';

export interface ParsedMeshTicket {
	readonly kind: MeshTicketKind;
	readonly ticket: string;
}

const BASE32 = 'abcdefghijklmnopqrstuvwxyz234567';
const INVITE_HEADER_BYTES = 66;
const JOIN_HEADER_BYTES = 48;
const MAX_NAME_BYTES = 63;
const MAX_ADDRESSES = 8;
const IPV4_BYTES = 1 + 4 + 2; // Family, IP and port.
const IPV6_BYTES = 1 + 16 + 2;
const MAX_JOIN_BYTES = JOIN_HEADER_BYTES + MAX_ADDRESSES * IPV6_BYTES + 1 + MAX_NAME_BYTES;
const MAX_BODY_CHARS = Math.ceil((MAX_JOIN_BYTES * 8) / 5);

function decodeBase32(body: string): Uint8Array | null {
	const bytes = new Uint8Array(Math.floor((body.length * 5) / 8));
	let offset = 0;
	let pending = 0;
	let bits = 0;
	for (const char of body) {
		pending = (pending << 5) | BASE32.indexOf(char);
		bits += 5;
		if (bits >= 8) {
			bits -= 8;
			bytes[offset++] = pending >> bits;
			pending &= (1 << bits) - 1;
		}
	}
	// Unpadded base32 can end with at most four unused bits, all zero.
	return bits < 5 && pending === 0 ? bytes : null;
}

function validJoinName(bytes: Uint8Array, offset: number): boolean {
	if (offset >= bytes.length) return false;
	const length = bytes[offset++];
	if (length > MAX_NAME_BYTES || offset + length !== bytes.length) return false;
	if (!length) return true;

	const name = bytes.subarray(offset);
	try {
		// Validate the wire encoding without exposing the device name to the page.
		const decoded = new TextDecoder('utf-8', { fatal: true }).decode(name);
		return !/[\u0000-\u001f\u007f-\u009f]/.test(decoded);
	} catch {
		return false;
	}
}

export function parseMeshTicket(raw: string | null | undefined): ParsedMeshTicket | null {
	if (typeof raw !== 'string') return null;
	let input = raw.trim();
	if (input.startsWith('#')) {
		input = input.slice(1).replace(/^(?:t|ticket)=/i, '');
	}
	if (input.length > 4 + MAX_BODY_CHARS || !/^nk[mj]1[a-z2-7]+$/i.test(input)) return null;

	const ticket = input.toLowerCase();
	const kind = ticket.startsWith('nkj1') ? 'join' : 'invite';
	const header = kind === 'join' ? JOIN_HEADER_BYTES : INVITE_HEADER_BYTES;
	const bytes = decodeBase32(ticket.slice(4));
	if (!bytes || bytes.length < header || bytes[0] !== 1) return null;
	if (!bytes.subarray(1, 33).some((byte) => byte !== 0)) return null;
	if (kind === 'join' && bytes.subarray(33, 39).some((byte) => byte < 0x30 || byte > 0x39)) {
		return null;
	}

	const count = bytes[header - 1];
	if (count > MAX_ADDRESSES) return null;

	let offset = header;
	for (let i = 0; i < count; i++) {
		const family = bytes[offset];
		const size = family === 4 ? IPV4_BYTES : family === 6 ? IPV6_BYTES : 0;
		if (!size || offset + size > bytes.length) return null;
		const port = (bytes[offset + size - 2] << 8) | bytes[offset + size - 1];
		if (port === 0) return null;
		offset += size;
	}
	if (kind === 'join' ? !validJoinName(bytes, offset) : offset !== bytes.length) return null;
	return { kind, ticket };
}

export function normalizeMeshTicket(raw: string | null | undefined): string | null {
	return parseMeshTicket(raw)?.ticket ?? null;
}

export const ANDROID_PAIR_PACKAGE = 'dev.nikgob.music';
export const ANDROID_PAIR_FALLBACK_URL = 'https://github.com/NikGob/music.nikgob/releases/latest';

export function isAndroidUserAgent(userAgent: string | null | undefined): boolean {
	return typeof userAgent === 'string' && /\bAndroid\b/i.test(userAgent);
}

export function buildMeshPairDeepLink(ticket: string | null | undefined): string | null {
	const normalized = normalizeMeshTicket(ticket);
	return normalized ? `${MESH_PAIR_SCHEME}?t=${normalized}` : null;
}

export function buildAndroidPairIntent(ticket: string | null | undefined): string | null {
	const deepLink = buildMeshPairDeepLink(ticket);
	if (!deepLink) return null;
	const target = deepLink.slice('nikgob://'.length);
	const fallback = encodeURIComponent(ANDROID_PAIR_FALLBACK_URL);
	return `intent://${target}#Intent;scheme=nikgob;package=${ANDROID_PAIR_PACKAGE};S.browser_fallback_url=${fallback};end`;
}
