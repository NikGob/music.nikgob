import { isIP } from 'node:net';

export function parseClientIp(raw: unknown): string | null {
	if (typeof raw !== 'string' || !raw || raw.length > 64 || /[\s%\x00-\x1f\x7f]/.test(raw)) return null;
	const endpoint = /^\[([^\]]+)\](?::(\d{1,5}))?$/.exec(raw) ?? /^([\d.]+):(\d{1,5})$/.exec(raw);
	if (endpoint && Number(endpoint[2]) > 65535) return null;
	const ip = endpoint?.[1] ?? raw;
	const family = isIP(ip);
	if (family === 4) return ip;
	if (family !== 6) return null;

	// URL canonicalizes both dotted and hexadecimal IPv4-mapped IPv6 suffixes.
	const canonical = new URL('http://[' + ip + ']').hostname.slice(1, -1);
	const mapped = /^::ffff:([\da-f]+):([\da-f]+)$/.exec(canonical);
	if (!mapped) return canonical;
	const hi = Number.parseInt(mapped[1], 16);
	const lo = Number.parseInt(mapped[2], 16);
	return [hi >> 8, hi & 255, lo >> 8, lo & 255].join('.');
}

type ProxySettings = { TRUST_CLOUDFLARE?: string; TRUST_PROXY_HOPS?: string };

export function extractClientIp(
	event: { request: Request; getClientAddress: () => string },
	settings: ProxySettings = process.env
): string {
	if (/^(1|true)$/i.test(settings.TRUST_CLOUDFLARE ?? '')) {
		const cf = parseClientIp(event.request.headers.get('cf-connecting-ip'));
		if (cf) return cf;
	}

	const rawHops = settings.TRUST_PROXY_HOPS?.trim() ?? '';
	const hops = /^\d+$/.test(rawHops) ? Math.min(32, Number(rawHops)) : 0;
	if (hops >= 1) {
		const xff = event.request.headers.get('x-forwarded-for') ?? '';
		const parts = xff.split(',').map((part) => part.trim()).filter(Boolean);
		if (parts.length >= hops) {
			const ip = parseClientIp(parts[parts.length - hops]);
			if (ip) return ip;
		}
	}
	try {
		return parseClientIp(event.getClientAddress()) ?? 'unknown';
	} catch {
		return 'unknown';
	}
}
