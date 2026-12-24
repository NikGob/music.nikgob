export const ANDROID_PACKAGE_NAME = 'dev.nikgob.music';
export const ANDROID_APP_RELATION = 'delegate_permission/common.handle_all_urls';

export function parseAndroidSha256Fingerprints(raw: string | null | undefined): string[] {
	const fingerprints = new Set<string>();
	for (const token of (raw ?? '').split(',')) {
		const fingerprint = token.trim();
		if (/^[0-9A-F]{2}(:[0-9A-F]{2}){31}$/i.test(fingerprint)) {
			fingerprints.add(fingerprint.toUpperCase());
		}
	}
	return [...fingerprints];
}

export function buildAssetLinksResponse(rawFingerprints: string | null | undefined): Response {
	const fingerprints = parseAndroidSha256Fingerprints(rawFingerprints);
	const headers = { 'Content-Type': 'application/json; charset=utf-8' };
	if (!fingerprints.length) {
		return Response.json(
			{ error: 'Not found' },
			{ status: 404, headers: { ...headers, 'Cache-Control': 'no-store' } }
		);
	}

	return Response.json(
		[
			{
				relation: [ANDROID_APP_RELATION],
				target: {
					namespace: 'android_app',
					package_name: ANDROID_PACKAGE_NAME,
					sha256_cert_fingerprints: fingerprints
				}
			}
		],
		{ headers: { ...headers, 'Cache-Control': 'public, max-age=3600' } }
	);
}
