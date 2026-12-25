import { randomBytes } from 'node:crypto';
import { BASELINE_SEED_ARGB, buildM3Theme } from './theme.js';

export function androidAssetLinks(raw = '') {
	const fingerprints = raw.split(',')
		.map((value) => value.trim())
		.filter((value) => /^[0-9A-F]{2}(:[0-9A-F]{2}){31}$/i.test(value))
		.map((value) => value.toUpperCase());
	if (!fingerprints.length) return [];

	return [{
		relation: ['delegate_permission/common.handle_all_urls'],
		target: {
			namespace: 'android_app',
			package_name: 'dev.nikgob.music',
			sha256_cert_fingerprints: [...new Set(fingerprints)]
		}
	}];
}

// Match share-web's English fallback and preserve header order for equal weights.
function pairLanguage(header = ''): 'ru' | 'en' {
	let language: 'ru' | 'en' = 'en';
	let best = 0;
	for (const entry of header.toLowerCase().split(',')) {
		const match = /^(ru|en)(?:-[a-z0-9]{1,8})*(?:\s*;\s*q=(0(?:\.\d{0,3})?|1(?:\.0{0,3})?))?$/.exec(entry.trim());
		if (!match) continue;
		const weight = Number(match[2] ?? 1);
		if (weight > best) {
			language = match[1] === 'ru' ? 'ru' : 'en';
			best = weight;
		}
	}
	return language;
}

// The only request input is the language preference. The browser handles the ticket locally.
export function renderPairPage(acceptLanguage?: string) {
	const lang = pairLanguage(acceptLanguage);
	const nonce = randomBytes(16).toString('base64');
	const html = pairHtml(lang, nonce);
	const headers = {
		'Content-Type': 'text/html; charset=utf-8',
		'Content-Length': String(Buffer.byteLength(html)),
		'Content-Language': lang,
		'Vary': 'Accept-Language',
		'Cache-Control': 'no-store',
		'Referrer-Policy': 'no-referrer',
		'X-Content-Type-Options': 'nosniff',
		'X-Frame-Options': 'DENY',
		'X-Robots-Tag': 'noindex, nofollow',
		'Content-Security-Policy': [
			"default-src 'none'",
			`script-src 'nonce-${nonce}'`,
			`style-src 'nonce-${nonce}'`,
			"base-uri 'none'",
			"form-action 'none'",
			"frame-ancestors 'none'"
		].join('; ')
	};
	return { headers, html };
}

const dark = buildM3Theme(BASELINE_SEED_ARGB).dark;

const strings = {
	ru: {
		title: 'Связать устройства',
		scan: 'Отсканируй QR-код из раздела Mesh в music.nikgob',
		open: 'Открыть в music.nikgob',
		copied: 'Скопировано',
		failed: 'Не удалось скопировать. Разреши доступ к буферу обмена и попробуй ещё раз.',
		validity: 'Ссылка действует 15 минут.',
		invite: {
			title: 'Войти в Mesh-сеть',
			subtitle: 'Открой music.nikgob, чтобы присоединить это устройство к Mesh-сети.',
			copy: 'Скопировать приглашение',
			validity: 'Приглашение действует 15 минут.'
		},
		join: {
			title: 'Добавить устройство в Mesh-сеть',
			subtitle: 'Открой music.nikgob на устройстве из твоей Mesh-сети, чтобы добавить это устройство.',
			copy: 'Скопировать код подключения',
			validity: 'Код подключения действует 15 минут.'
		},
		network: 'Подключи оба устройства к одной локальной сети (LAN) или сети Tailscale.',
		privacy: 'Эта страница не отправляет код на сервер.'
	},
	en: {
		title: 'Pair your devices',
		scan: 'Scan a Mesh QR code from music.nikgob',
		open: 'Open in music.nikgob',
		copied: 'Copied',
		failed: 'Couldn’t copy. Allow clipboard access and try again.',
		validity: 'The link is valid for 15 minutes.',
		invite: {
			title: 'Join a Mesh network',
			subtitle: 'Open music.nikgob to join this device to the Mesh network.',
			copy: 'Copy invitation',
			validity: 'The invitation is valid for 15 minutes.'
		},
		join: {
			title: 'Add this device to your Mesh network',
			subtitle: 'Open music.nikgob on a device in your Mesh network to add this device.',
			copy: 'Copy pairing code',
			validity: 'The pairing code is valid for 15 minutes.'
		},
		network: 'Connect both devices to the same LAN or Tailscale network.',
		privacy: 'This page never sends the code to the server.'
	}
} as const;

const styles = `
	* { box-sizing: border-box }
	[hidden] { display: none !important }
	body {
		margin: 0;
		min-height: 100vh;
		min-height: 100svh;
		display: flex;
		padding: clamp(12px, 4vw, 32px);
		background: radial-gradient(ellipse at 50% 20%, ${dark.primaryContainer}42, transparent 70%) ${dark.surfaceContainerLowest};
		color: ${dark.onSurface};
		font: 1rem/1.45 system-ui, sans-serif;
		overflow-wrap: anywhere;
	}
	main {
		margin: auto;
		width: min(100%, 27rem);
		padding: clamp(18px, 6vw, 32px);
		background: ${dark.surfaceContainerLow};
		border: 1px solid ${dark.outlineVariant}80;
		border-radius: 36px;
		box-shadow: 0 16px 64px #0003;
		text-align: center;
	}
	header, a, button {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: 10px;
		font-weight: 650;
	}
	header { letter-spacing: -.035em }
	header svg, li svg { color: ${dark.primary} }
	.art {
		display: block;
		width: 100%;
		max-height: clamp(108px, 24vh, 174px);
		margin: 14px auto;
	}
	h1, p, ul { margin: 0 }
	h1 {
		font-size: clamp(1.55rem, 7.6vw, 2rem);
		font-weight: 650;
		line-height: 1.15;
		letter-spacing: -.04em;
		text-wrap: balance;
	}
	#scan, #subtitle { margin-top: 12px; text-wrap: balance }
	#subtitle { color: ${dark.onSurfaceVariant}; font-size: .9375rem }
	a, button {
		width: 100%;
		border: 0;
		padding: 12px 14px;
		text-decoration: none;
		cursor: pointer;
	}
	a {
		margin-top: 22px;
		min-height: 56px;
		border-radius: 28px;
		background: ${dark.primary};
		color: ${dark.onPrimary};
	}
	button {
		margin-top: 10px;
		min-height: 48px;
		border-radius: 16px;
		background: ${dark.secondaryContainer};
		color: ${dark.onSecondaryContainer};
		font: 600 .9375rem/1.4 system-ui, sans-serif;
	}
	:is(a, button):hover { filter: brightness(1.1) }
	:is(a, button):active { border-radius: 12px }
	:is(a, button):focus-visible { outline: 3px solid ${dark.tertiary}; outline-offset: 3px }
	#status:not(:empty) { margin-top: 12px; color: ${dark.primary}; font-size: .9375rem }
	ul {
		border-top: 1px solid ${dark.outlineVariant};
		padding: 18px 0 0;
		margin-top: 22px;
		color: ${dark.onSurfaceVariant};
		text-align: left;
		font-size: .875rem;
	}
	li { display: flex; gap: 12px }
	li + li { margin-top: 12px }
	.icon { flex: none; width: 20px; height: 20px }
	textarea { position: fixed; top: 0; left: 0; opacity: 0; font-size: 16px }
	@media (max-height: 600px) {
		body { padding-block: 8px }
		main { padding-block: 16px }
		.art { margin-block: 6px; max-height: 94px }
		a, ul { margin-top: 14px }
		ul { padding-top: 12px }
		li + li { margin-top: 8px }
	}
`;

const artwork = `
<svg class="art" viewBox="0 0 340 164" aria-hidden="true" fill="none">
	<g stroke="${dark.primary}" stroke-width="2" opacity=".24">
		<path d="M2 91Q36 24 92 70T242 86T338 59"/>
		<path d="M2 104Q36 37 92 83T242 99T338 72"/>
		<path d="M2 117Q36 50 92 96T242 112T338 85"/>
	</g>
	<path fill="${dark.tertiary}" d="M45 15Q46 30 60 31Q46 32 45 47Q44 32 30 31Q44 30 45 15M303 112Q304 123 315 124Q304 125 303 136Q302 125 291 124Q302 123 303 112"/>
	<g transform="rotate(-6 143 82)">
		<rect x="57" y="24" width="172" height="108" rx="14" fill="${dark.primary}"/>
		<rect x="63" y="30" width="160" height="96" rx="9" fill="${dark.primaryContainer}"/>
		<path fill="${dark.secondary}" d="M43 130H243Q242 142 229 142H57Q44 142 43 130"/>
		<path stroke="${dark.onPrimary}" stroke-width="4" stroke-linecap="round" d="M129 132h28"/>
		<circle cx="114" cy="78" r="39" fill="${dark.surfaceContainerLowest}"/>
		<g stroke="${dark.secondary}" stroke-width="1.5" opacity=".55">
			<path d="M81 78a33 33 0 0 1 33-33m33 33a33 33 0 0 1-33 33"/>
			<path d="M87 78a27 27 0 0 1 27-27m27 27a27 27 0 0 1-27 27"/>
		</g>
		<circle cx="114" cy="78" r="15" fill="${dark.tertiary}"/>
		<circle cx="114" cy="78" r="4" fill="${dark.onTertiary}"/>
		<path stroke="${dark.onPrimaryContainer}" stroke-linecap="round" stroke-width="5" d="M165 78v2m8-12v22m8-33v44m8-30v16m8-23v30m8-19v8"/>
	</g>
	<g transform="rotate(12 242 89)">
		<rect x="205" y="25" width="74" height="130" rx="18" fill="${dark.tertiary}" stroke="${dark.surfaceContainerLow}" stroke-width="4"/>
		<rect x="212" y="32" width="60" height="116" rx="12" fill="${dark.onTertiary}"/>
		<path stroke="${dark.tertiary}" stroke-width="4" stroke-linecap="round" d="M236 40h12m-16 100h20"/>
		<path fill="${dark.tertiary}" d="M242 58Q253 48 258 63Q273 64 266 79Q275 91 261 96Q260 111 246 105Q235 116 228 102Q213 103 218 88Q207 78 220 70Q219 55 234 61Q238 58 242 58"/>
		<path fill="${dark.onTertiary}" d="M240 69l14-3v8l-10 2v13a7 6 0 1 1-4-5.5z"/>
		<path stroke="${dark.tertiary}" stroke-width="3" stroke-linecap="round" d="M223 121h38"/>
		<circle cx="237" cy="121" r="4" fill="${dark.tertiary}"/>
	</g>
</svg>`;

function icon(path: string): string {
	return `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor"
		stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="${path}"/></svg>`;
}

function pairHtml(lang: 'ru' | 'en', nonce: string): string {
	const t = strings[lang];
	return `<!doctype html>
<html lang="${lang}">
<head>
	<meta charset="utf-8">
	<meta name="viewport" content="width=device-width, initial-scale=1">
	<meta name="color-scheme" content="dark">
	<meta name="referrer" content="no-referrer">
<script nonce="${nonce}">
(() => {
	let ticket = readTicket();
	let initialTicket = true;
	let scan, open, copy, status;

	// Validate the length-prefixed UTF-8 name without turning it into display text.
	function validJoinName(bytes, offset) {
		if (offset >= bytes.length) return false;
		const length = bytes[offset++];
		if (length > 63 || offset + length !== bytes.length) return false;
		while (offset < bytes.length) {
			const lead = bytes[offset++];
			if (lead < 0x20 || lead === 0x7f) return false;
			if (lead < 0x80) continue;
			if (lead < 0xc2 || lead > 0xf4) return false;
			const count = lead < 0xe0 ? 1 : lead < 0xf0 ? 2 : 3;
			if (offset + count > bytes.length) return false;
			// Limit the second byte to exclude C1 controls (U+0080..U+009F), overlong forms, surrogates and values above U+10FFFF.
			const second = bytes[offset];
			if ((lead === 0xc2 && second < 0xa0)
				|| (lead === 0xe0 && second < 0xa0) || (lead === 0xed && second > 0x9f)
				|| (lead === 0xf0 && second < 0x90) || (lead === 0xf4 && second > 0x8f)) return false;
			for (let i = 0; i < count; i++) {
				if ((bytes[offset++] & 0xc0) !== 0x80) return false;
			}
		}
		return true;
	}

	function readTicket() {
		const hash = window.location.hash;
		try {
			history.replaceState(null, '', window.location.pathname);
		} catch {
			// Some browsers restrict history changes.
		}

		const fragment = hash.replace(/^#/, '').trim().replace(/^(?:t|ticket)=/i, '');
		const maxAddresses = 8;
		const maxBytes = 48 + maxAddresses * 19 + 1 + 63; // Join header, IPv6 entries and name.
		if (fragment.length > 4 + Math.ceil(maxBytes * 8 / 5) || !/^nk[mj]1[a-z2-7]+$/i.test(fragment)) return '';
		const normalized = fragment.toLowerCase();
		const join = normalized.startsWith('nkj1');
		const headerSize = join ? 48 : 66;

		const alphabet = 'abcdefghijklmnopqrstuvwxyz234567';
		const bytes = [];
		let value = 0;
		let bits = 0;
		for (const symbol of normalized.slice(4)) {
			value = (value << 5) | alphabet.indexOf(symbol);
			bits += 5;
			if (bits >= 8) {
				bits -= 8;
				bytes.push(value >> bits);
				value &= (1 << bits) - 1;
			}
		}
		// Unpadded base32 can end with at most four unused bits, all zero.
		if (bits >= 5 || value !== 0) return '';

		// The v1 header ends with the address count. Each IP is followed by a two-byte port.
		const count = bytes[headerSize - 1];
		if (bytes.length < headerSize || bytes[0] !== 1 || count > maxAddresses) return '';
		if (!bytes.slice(1, 33).some(byte => byte !== 0)) return '';
		if (join && bytes.slice(33, 39).some(byte => byte < 0x30 || byte > 0x39)) return '';
		let offset = headerSize;
		for (let i = 0; i < count; i++) {
			const family = bytes[offset];
			const size = family === 4 ? 7 : family === 6 ? 19 : 0;
			if (!size || offset + size > bytes.length) return '';
			if ((bytes[offset + size - 2] | bytes[offset + size - 1]) === 0) return '';
			offset += size;
		}
		if (join ? !validJoinName(bytes, offset) : offset !== bytes.length) return '';
		return normalized;
	}

	async function copyTicket(current) {
		try {
			await navigator.clipboard.writeText(current);
			return true;
		} catch {
			if (ticket !== current) return false;
			const field = document.createElement('textarea');
			field.readOnly = true;
			field.value = current;
			document.body.appendChild(field);
			try {
				field.select();
				return document.execCommand('copy');
			} catch {
				return false;
			} finally {
				field.remove();
				copy.focus({ preventScroll: true });
			}
		}
	}

	async function onCopy() {
		if (!ticket) return;
		const current = ticket;
		status.textContent = '';
		const copied = await copyTicket(current);
		if (ticket === current) {
			status.textContent = copied ? ${JSON.stringify(t.copied)} : ${JSON.stringify(t.failed)};
		}
	}

	function showTicket(autoOpen) {
		const text = !ticket ? ${JSON.stringify({ title: t.title, validity: t.validity })}
			: ticket.startsWith('nkj1') ? ${JSON.stringify(t.join)} : ${JSON.stringify(t.invite)};
		document.getElementById('title').textContent = text.title;
		const subtitle = document.getElementById('subtitle');
		subtitle.textContent = text.subtitle || '';
		subtitle.hidden = !ticket;
		document.getElementById('copy-label').textContent = text.copy || '';
		document.getElementById('validity-text').textContent = text.validity;
		status.textContent = '';
		scan.hidden = Boolean(ticket);
		open.hidden = !ticket;
		copy.disabled = !ticket;
		copy.hidden = !ticket;
		if (!ticket) {
			open.removeAttribute('href');
			return;
		}

		const deepLink = 'nikgob://pair?t=' + ticket;
		open.href = deepLink;
		if (!autoOpen) return;
		try {
			window.location.replace(deepLink);
		} catch {
			// Some browsers require a tap to open the app.
		}
	}

	window.addEventListener('load', () => {
		scan = document.getElementById('scan');
		open = document.getElementById('open');
		copy = document.getElementById('copy');
		status = document.getElementById('status');
		copy.addEventListener('click', onCopy);
		showTicket(initialTicket);
	}, { once: true });
	window.addEventListener('hashchange', () => {
		initialTicket = false;
		ticket = readTicket();
		if (open) showTicket(false);
	});
})();
</script>
	<title>${t.title} · music.nikgob</title>
	<style nonce="${nonce}">${styles}</style>
</head>
<body>
<main>
	<header>${icon('M2 10v4m5-9v14m5-17v20m5-15v10m5-7v4')}music.nikgob</header>
	${artwork}
	<h1 id="title">${t.title}</h1>
	<p id="subtitle" hidden></p>
	<p id="scan">${t.scan}</p>
	<a id="open" hidden>${t.open}${icon('M5 19 19 5M6 5h13v13')}</a>
	<button id="copy" type="button" hidden disabled>
		${icon('M8 8h13v13H8zM15 4V3H3v12h1')}<span id="copy-label"></span>
	</button>
	<p id="status" role="status" aria-atomic="true"></p>
	<ul>
		<li>${icon('M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0M12 7v5l3 2')}<span id="validity-text">${t.validity}</span></li>
		<li>${icon('M2 8a16 16 0 0 1 20 0M5 12a11 11 0 0 1 14 0M8 16a6 6 0 0 1 8 0M12 20h.01')}${t.network}</li>
		<li>${icon('M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3M12 15v2')}${t.privacy}</li>
	</ul>
</main>
</body>
</html>`;
}
