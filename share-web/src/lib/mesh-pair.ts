export const MESH_PAIR_SCHEME = 'nikgob://pair';

export const PAIR_SECURITY_HEADERS: Record<string, string> = {
	'Cache-Control': 'no-store',
	'Referrer-Policy': 'no-referrer',
	'X-Robots-Tag': 'noindex, nofollow',
	'X-Frame-Options': 'DENY',
	'X-Content-Type-Options': 'nosniff'
};

const BASE32 = 'abcdefghijklmnopqrstuvwxyz234567';
const HEADER_BYTES = 66; // Version, holder, invite, secret, expiry and address count.
const MAX_ADDRESSES = 8;
const IPV4_BYTES = 1 + 4 + 2; // Family, IP and port.
const IPV6_BYTES = 1 + 16 + 2;
const MAX_BODY_CHARS = Math.ceil(((HEADER_BYTES + MAX_ADDRESSES * IPV6_BYTES) * 8) / 5);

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

export function normalizeMeshTicket(raw: string | null | undefined): string | null {
	if (typeof raw !== 'string') return null;
	const ticket = raw.trim().replace(/^#/, '');
	if (ticket.length > 4 + MAX_BODY_CHARS || !/^nkm1[a-z2-7]+$/i.test(ticket)) return null;

	const normalized = ticket.toLowerCase();
	const bytes = decodeBase32(normalized.slice(4));
	if (!bytes || bytes.length < HEADER_BYTES || bytes[0] !== 1) return null;
	const count = bytes[HEADER_BYTES - 1];
	if (count > MAX_ADDRESSES) return null;

	let offset = HEADER_BYTES;
	for (let i = 0; i < count; i++) {
		const family = bytes[offset];
		if (family === 4) offset += IPV4_BYTES;
		else if (family === 6) offset += IPV6_BYTES;
		else return null;
	}
	return offset === bytes.length ? normalized : null;
}

export function buildMeshPairDeepLink(ticket: string | null | undefined): string | null {
	const normalized = normalizeMeshTicket(ticket);
	return normalized ? `${MESH_PAIR_SCHEME}?t=${normalized}` : null;
}
