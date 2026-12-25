/** The first line every served installer must start with. */
export const INSTALL_SCRIPT_SHEBANG = '#!/bin/sh\n';

/**
 * The response for `/install.sh`: the repository's installer as plain text
 * (shown in a browser, piped to a file by curl), with LF line endings so
 * `sh` never sees a stray carriage return. Anything that is not a POSIX sh
 * script is never served.
 */
export function buildInstallScriptResponse(script: string | null | undefined): Response {
	const body = (script ?? '').replace(/\r\n/g, '\n');
	const common = {
		'Content-Type': 'text/plain; charset=utf-8',
		'X-Content-Type-Options': 'nosniff'
	};
	if (!body.startsWith(INSTALL_SCRIPT_SHEBANG)) {
		return new Response('install.sh is unavailable\n', {
			status: 503,
			headers: { ...common, 'Cache-Control': 'no-store' }
		});
	}
	return new Response(body, {
		headers: {
			...common,
			'Cache-Control': 'public, max-age=300',
			'Content-Disposition': 'inline; filename="install.sh"'
		}
	});
}
