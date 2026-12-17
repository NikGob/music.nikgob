import assert from 'node:assert/strict';
import { afterEach, describe, it } from 'node:test';
import {
	APP_LAUNCH_FALLBACK_MS,
	APP_LAUNCH_LATE_HANDOFF_MS,
	watchAppLaunch
} from '../src/lib/components/app-launch.ts';

class FakeTarget {
	constructor() {
		this.listeners = new Map();
	}

	addEventListener(type, fn) {
		let set = this.listeners.get(type);
		if (!set) {
			set = new Set();
			this.listeners.set(type, set);
		}
		set.add(fn);
	}

	removeEventListener(type, fn) {
		this.listeners.get(type)?.delete(fn);
	}

	dispatch(type) {
		for (const fn of [...(this.listeners.get(type) ?? [])]) fn();
	}

	count(type) {
		return this.listeners.get(type)?.size ?? 0;
	}
}

const savedGlobals = new Map();

function setGlobal(name, value) {
	if (!savedGlobals.has(name)) savedGlobals.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
	Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
}

function installFakeDom({ visibilityState = 'visible', focused = true } = {}) {
	const win = new FakeTarget();
	const doc = new FakeTarget();
	doc.visibilityState = visibilityState;
	doc.hasFocus = () => focused;
	setGlobal('window', win);
	setGlobal('document', doc);
	return { win, doc };
}

afterEach(() => {
	for (const [name, descriptor] of savedGlobals) {
		if (descriptor) Object.defineProperty(globalThis, name, descriptor);
		else delete globalThis[name];
	}
	savedGlobals.clear();
});

describe('watchAppLaunch', () => {
	it('uses generous default windows for cold starts and late handoff', () => {
		assert.ok(APP_LAUNCH_FALLBACK_MS >= 2800);
		assert.ok(APP_LAUNCH_LATE_HANDOFF_MS >= 4000);
	});

	it('cancels fallback when window blurs before timeout', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		const { win, doc } = installFakeDom();
		let misses = 0;
		let handoffs = 0;

		watchAppLaunch({ onMiss: () => misses++, onHandoff: () => handoffs++ });

		t.mock.timers.tick(1500);
		win.dispatch('blur');
		t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS + APP_LAUNCH_LATE_HANDOFF_MS);

		assert.equal(misses, 0);
		assert.equal(handoffs, 0);
		assert.equal(win.count('blur'), 0);
		assert.equal(doc.count('visibilitychange'), 0);
	});

	it('cancels fallback when document becomes hidden or pagehide fires', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		for (const trigger of ['visibility', 'pagehide']) {
			const { win, doc } = installFakeDom();
			let misses = 0;

			watchAppLaunch({ onMiss: () => misses++ });
			t.mock.timers.tick(1000);
			if (trigger === 'visibility') {
				doc.visibilityState = 'hidden';
				doc.dispatch('visibilitychange');
			} else {
				win.dispatch('pagehide');
			}
			t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS + APP_LAUNCH_LATE_HANDOFF_MS);

			assert.equal(misses, 0, trigger);
			assert.equal(win.count('blur'), 0, trigger);
			assert.equal(win.count('pagehide'), 0, trigger);
			assert.equal(doc.count('visibilitychange'), 0, trigger);
		}
	});

	it('fires onMiss when page stays focused and auto-dismisses on late blur', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		const { win, doc } = installFakeDom();
		let misses = 0;
		let handoffs = 0;

		watchAppLaunch({ onMiss: () => misses++, onHandoff: () => handoffs++ });

		t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS - 1);
		assert.equal(misses, 0);

		t.mock.timers.tick(1);
		assert.equal(misses, 1);
		assert.equal(handoffs, 0);
		assert.equal(win.count('blur'), 1, 'keeps watching for slow cold-start handoff');

		t.mock.timers.tick(500);
		win.dispatch('blur');
		assert.equal(handoffs, 1, 'late blur auto-dismisses stale failure toast');
		assert.equal(win.count('blur'), 0);
		assert.equal(doc.count('visibilitychange'), 0);
	});

	it('auto-dismisses on late visibilitychange(hidden) after fallback fires', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		const { doc } = installFakeDom();
		let misses = 0;
		let handoffs = 0;

		watchAppLaunch({ onMiss: () => misses++, onHandoff: () => handoffs++ });

		t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS);
		assert.equal(misses, 1);
		doc.visibilityState = 'hidden';
		doc.dispatch('visibilitychange');
		assert.equal(handoffs, 1);
	});

	it('cleans up late listeners after lateHandoffMs expires', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		const { win, doc } = installFakeDom();
		let misses = 0;
		let handoffs = 0;

		watchAppLaunch({ onMiss: () => misses++, onHandoff: () => handoffs++ });

		t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS);
		assert.equal(misses, 1);
		assert.equal(win.count('blur'), 1);
		t.mock.timers.tick(APP_LAUNCH_LATE_HANDOFF_MS);
		assert.equal(win.count('blur'), 0);
		assert.equal(doc.count('visibilitychange'), 0);
		win.dispatch('blur');
		assert.equal(handoffs, 0);
	});

	it('supports explicit cancel before fallback fires', (t) => {
		t.mock.timers.enable({ apis: ['setTimeout'] });
		const { win, doc } = installFakeDom();
		let misses = 0;

		const cancel = watchAppLaunch({ onMiss: () => misses++ });
		cancel();
		t.mock.timers.tick(APP_LAUNCH_FALLBACK_MS + APP_LAUNCH_LATE_HANDOFF_MS);

		assert.equal(misses, 0);
		assert.equal(win.count('blur'), 0);
		assert.equal(doc.count('visibilitychange'), 0);
	});
});
