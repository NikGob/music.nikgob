import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { describe, it } from 'node:test';
import { buildInstallScriptResponse } from '../src/lib/server/install-script.ts';

const installer = readFileSync(new URL('../../install.sh', import.meta.url), 'utf8');

/** The installer's lines that run something (comments, heredoc help and messages left out). */
function commandLines(text) {
	const lines = [];
	let heredoc = false;
	for (const line of text.split(/\r?\n/)) {
		if (heredoc) {
			heredoc = line !== 'EOF';
			continue;
		}
		if (/<<\s*'?EOF'?/.test(line)) heredoc = true;
		const trimmed = line.trim();
		if (!trimmed || trimmed.startsWith('#')) continue;
		lines.push(trimmed);
	}
	return lines;
}

describe('/install.sh', () => {
	it('serves the repository installer as plain UTF-8 text with a short public cache', async () => {
		const response = buildInstallScriptResponse(installer);
		assert.equal(response.status, 200);
		assert.equal(response.headers.get('Content-Type'), 'text/plain; charset=utf-8');
		assert.equal(response.headers.get('X-Content-Type-Options'), 'nosniff');
		assert.equal(response.headers.get('Cache-Control'), 'public, max-age=300');
		assert.equal(response.headers.get('Content-Disposition'), 'inline; filename="install.sh"');
		const body = await response.text();
		assert.ok(body.startsWith('#!/bin/sh\n'));
		assert.ok(!body.includes('\r'), 'LF only');
		assert.equal(body, installer.replace(/\r\n/g, '\n'));
	});

	it('turns CRLF checkouts into LF so sh never sees a carriage return', async () => {
		const response = buildInstallScriptResponse('#!/bin/sh\r\nset -eu\r\necho ok\r\n');
		assert.equal(response.status, 200);
		assert.equal(await response.text(), '#!/bin/sh\nset -eu\necho ok\n');
	});

	it('never serves anything that is not a POSIX sh script', async () => {
		for (const script of [undefined, null, '', '<!doctype html>', '#!/bin/bash\necho', ' #!/bin/sh\n']) {
			const response = buildInstallScriptResponse(script);
			assert.equal(response.status, 503);
			assert.equal(response.headers.get('Content-Type'), 'text/plain; charset=utf-8');
			assert.equal(response.headers.get('Cache-Control'), 'no-store');
			assert.equal(await response.text(), 'install.sh is unavailable\n');
		}
	});

	it('bundles the root install.sh into the GET handler', () => {
		const route = readFileSync(new URL('../src/routes/install.sh/+server.ts', import.meta.url), 'utf8');
		assert.match(route, /import\s+script\s+from\s+['"]\.\.\/\.\.\/\.\.\/\.\.\/install\.sh\?raw['"]/);
		assert.match(route, /export const GET:\s*RequestHandler\s*=\s*\(\)\s*=>\s*buildInstallScriptResponse\(script\)/);
	});
});

describe('install.sh', () => {
	const lines = commandLines(installer);

	it('is strict POSIX sh without bashisms', () => {
		assert.ok(installer.startsWith('#!/bin/sh\n'));
		assert.ok(lines.includes('set -eu'));
		for (const line of lines) {
			assert.doesNotMatch(line, /\[\[|\]\]|^function\s|\blocal\s|\$\{[^}]*\/\/|<<<|\bsource\s|\bdeclare\s|\bpipefail\b|\$\{[A-Za-z_]+:[0-9]/, line);
		}
		const sh = spawnSync('sh', ['-n'], { input: installer, encoding: 'utf8' });
		if (!sh.error) assert.equal(sh.status, 0, sh.stderr);
	});

	it('never runs sudo (it only tells how to enable linger)', () => {
		for (const line of lines.filter((l) => /\bsudo\b/.test(l))) {
			assert.match(line, /^say "to keep it running without a login session: sudo loginctl enable-linger \$\(id -un\)"$/);
		}
	});

	it('offers the documented options and the release builds', () => {
		for (const flag of ['--desktop)', '--daemon)', '--version)', '--no-start)', '-h|--help)']) {
			assert.ok(installer.includes(flag), flag);
		}
		assert.ok(installer.includes('name="nikgobd-$version-linux-$arch"'));
		assert.ok(installer.includes('name="music.nikgob-$version-linux-x86_64"'));
		assert.ok(installer.includes("-w '%{url_effective}' \"$repo/releases/latest\""));
		assert.ok(installer.includes('base="$repo/releases/download/$tag"'));
	});

	it('checks every build against SHA256SUMS.txt before unpacking it', () => {
		assert.ok(installer.includes('fetch "$base/SHA256SUMS.txt" "$tmp/SHA256SUMS.txt"'));
		assert.ok(installer.includes('refusing to install it'));
		assert.ok(installer.includes('publishes no SHA256SUMS.txt'));
		const verify = installer.indexOf('[ "$have" = "$want" ]');
		assert.ok(verify > 0 && verify < installer.indexOf('tar -xzf'), 'verified before tar');
		assert.ok(installer.includes('trap \'rm -rf "$tmp"\' EXIT'));
	});

	it('installs nikgobd where the release README and the LAN installer do', () => {
		for (const part of [
			'bin="$HOME/.local/bin"',
			'conf="${XDG_CONFIG_HOME:-$HOME/.config}"',
			'mkdir -p "$bin" "$conf/nikgob" "$conf/systemd/user"',
			'systemctl --user stop nikgobd 2>/dev/null || true',
			"sed -e 's/^api_address/#api_address/' -e 's/^name =/#name =/' -e 's/^kind =/#kind =/' -e 's/^output_device/#output_device/'",
			'if [ ! -f "$conf/nikgob/nikgobd.toml" ]; then',
			'install -m 644 "$tmp/$name/nikgobd.service" "$conf/systemd/user/nikgobd.service"',
			'"$bin/nikgobd" pair "$ticket"',
			'systemctl --user daemon-reload',
			'systemctl --user enable --now nikgobd >/dev/null'
		]) {
			assert.ok(installer.includes(part), part);
		}
	});
});
