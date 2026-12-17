export const APP_LAUNCH_FALLBACK_MS = 3000;
export const APP_LAUNCH_LATE_HANDOFF_MS = 6000;

export interface AppLaunchCallbacks {
	onMiss: () => void;
	onHandoff?: () => void;
}

export interface AppLaunchOptions {
	fallbackMs?: number;
	lateHandoffMs?: number;
}

/**
 * Watches for the OS/browser handing focus away after clicking a custom
 * protocol link (`nikgob://`). If focus stays on the page past `fallbackMs`,
 * calls `onMiss`, while keeping listeners alive for `lateHandoffMs` so a slow
 * cold start that takes focus shortly after still dismisses the fallback toast.
 */
export function watchAppLaunch(
	callbacks: AppLaunchCallbacks,
	options: AppLaunchOptions = {}
): () => void {
	const fallbackMs = options.fallbackMs ?? APP_LAUNCH_FALLBACK_MS;
	const lateHandoffMs = options.lateHandoffMs ?? APP_LAUNCH_LATE_HANDOFF_MS;

	let active = true;
	let handedOff = false;
	let missShown = false;
	let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
	let lateTimer: ReturnType<typeof setTimeout> | null = null;

	const cleanup = () => {
		if (!active) return;
		active = false;
		if (fallbackTimer !== null) {
			clearTimeout(fallbackTimer);
			fallbackTimer = null;
		}
		if (lateTimer !== null) {
			clearTimeout(lateTimer);
			lateTimer = null;
		}
		window.removeEventListener('blur', handleHandoff);
		window.removeEventListener('pagehide', handleHandoff);
		document.removeEventListener('visibilitychange', handleVisibility);
	};

	const handleHandoff = () => {
		if (!active) return;
		handedOff = true;
		const dismissLateMiss = missShown;
		cleanup();
		if (dismissLateMiss) callbacks.onHandoff?.();
	};

	const handleVisibility = () => {
		if (document.visibilityState === 'hidden') handleHandoff();
	};

	window.addEventListener('blur', handleHandoff);
	window.addEventListener('pagehide', handleHandoff);
	document.addEventListener('visibilitychange', handleVisibility);

	fallbackTimer = setTimeout(() => {
		fallbackTimer = null;
		if (!active) return;
		if (!handedOff && document.visibilityState === 'visible' && document.hasFocus()) {
			missShown = true;
			callbacks.onMiss();
			if (lateHandoffMs > 0) {
				lateTimer = setTimeout(cleanup, lateHandoffMs);
			} else {
				cleanup();
			}
		} else {
			cleanup();
		}
	}, fallbackMs);

	return cleanup;
}
