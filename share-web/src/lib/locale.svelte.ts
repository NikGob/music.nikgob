import { getContext, onMount, setContext } from 'svelte';
import {
	detectClientLocale,
	messagesFor,
	persistLocale,
	type Locale,
	type Messages
} from './i18n';

const LOCALE_CTX = Symbol('nikgob-locale');

export interface LocaleState {
	readonly locale: Locale;
	readonly t: Messages;
	set(next: Locale): void;
	toggle(): Locale;
}

export function initLocale(initial: () => Locale): LocaleState {
	let current = $state<Locale>(initial());

	$effect(() => {
		current = initial();
	});

	$effect(() => {
		if (typeof document !== 'undefined') {
			document.documentElement.lang = current;
		}
	});

	onMount(() => {
		const params = new URLSearchParams(window.location.search);
		if (params.has('lang')) {
			document.documentElement.lang = current;
			return;
		}
		const stored = detectClientLocale(current);
		if (stored !== current) {
			current = stored;
			persistLocale(stored);
		} else {
			document.documentElement.lang = current;
		}
	});

	const state: LocaleState = {
		get locale() {
			return current;
		},
		get t() {
			return messagesFor(current);
		},
		set(next: Locale) {
			current = next;
			persistLocale(next);
		},
		toggle() {
			const next: Locale = current === 'ru' ? 'en' : 'ru';
			current = next;
			persistLocale(next);
			return next;
		}
	};

	return setContext(LOCALE_CTX, state);
}

export function useLocale(): LocaleState {
	return getContext<LocaleState>(LOCALE_CTX);
}
