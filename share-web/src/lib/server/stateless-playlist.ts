import { deflateRawSync, inflateRawSync } from 'node:zlib';
import {
	base64UrlToBytes,
	bytesToBase64Url,
	MAX_STATELESS_DECOMPRESSED_BYTES,
	parseStatelessPlaylistObject,
	type StatelessPlaylistPayloadV1
} from '$lib/stateless-playlist';
import type { ShareCard } from '$lib/types';

/**
 * Server-side raw-DEFLATE decoder with hard `maxOutputLength` cap (32 KB)
 * to prevent zip-bomb memory exhaustion. Performs zero DB or network I/O.
 */
export function decodeStatelessPlaylistToken(token: string): ShareCard | null {
	const compressed = base64UrlToBytes(token);
	if (!compressed) return null;
	try {
		const inflated = inflateRawSync(compressed, {
			maxOutputLength: MAX_STATELESS_DECOMPRESSED_BYTES
		});
		const parsed: unknown = JSON.parse(inflated.toString('utf8'));
		return parseStatelessPlaylistObject(parsed);
	} catch {
		return null;
	}
}

export function encodeStatelessPlaylistToken(payload: StatelessPlaylistPayloadV1): string {
	const json = Buffer.from(JSON.stringify(payload), 'utf8');
	const deflated = deflateRawSync(json, { level: 9 });
	return bytesToBase64Url(deflated);
}
