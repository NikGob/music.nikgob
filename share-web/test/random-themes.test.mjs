import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { pickRandomTheme, RANDOM_M3_THEMES } from '../src/lib/server/random-themes.ts';

const ROLES = [
	'surface',
	'surfaceDim',
	'surfaceContainerLowest',
	'surfaceContainerLow',
	'surfaceContainer',
	'surfaceContainerHigh',
	'surfaceContainerHighest',
	'onSurface',
	'onSurfaceVariant',
	'primary',
	'onPrimary',
	'primaryContainer',
	'onPrimaryContainer',
	'secondary',
	'onSecondary',
	'secondaryContainer',
	'onSecondaryContainer',
	'tertiary',
	'onTertiary',
	'tertiaryContainer',
	'onTertiaryContainer',
	'outline',
	'outlineVariant',
	'inverseSurface',
	'inverseOnSurface',
	'inversePrimary'
];

const HEX = /^#[0-9a-f]{6}$/;

function luminance(hex) {
	const [r, g, b] = [1, 3, 5].map((offset) => Number.parseInt(hex.slice(offset, offset + 2), 16));
	return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

describe('RANDOM_M3_THEMES', () => {
	it('ships a non empty palette set', () => {
		assert.ok(RANDOM_M3_THEMES.length > 0);
	});

	it('gives every theme a seed and both schemes', () => {
		for (const theme of RANDOM_M3_THEMES) {
			assert.match(theme.seedHex, HEX);
			assert.deepEqual(Object.keys(theme.dark).sort(), [...ROLES].sort(), theme.seedHex);
			assert.deepEqual(Object.keys(theme.light).sort(), [...ROLES].sort(), theme.seedHex);
		}
	});

	it('uses plain hex colours for every role', () => {
		for (const theme of RANDOM_M3_THEMES) {
			for (const role of ROLES) {
				assert.match(theme.dark[role], HEX, `${theme.seedHex} dark ${role}`);
				assert.match(theme.light[role], HEX, `${theme.seedHex} light ${role}`);
			}
		}
	});

	it('keeps dark surfaces darker than light surfaces', () => {
		for (const theme of RANDOM_M3_THEMES) {
			assert.ok(luminance(theme.dark.surface) < luminance(theme.light.surface), theme.seedHex);
		}
	});
});

describe('pickRandomTheme', () => {
	it('returns one of the bundled themes', () => {
		for (let i = 0; i < 20; i++) {
			assert.ok(RANDOM_M3_THEMES.includes(pickRandomTheme()));
		}
	});
});
