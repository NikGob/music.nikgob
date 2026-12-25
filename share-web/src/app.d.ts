declare global {
	namespace App {
		interface Locals {
			clientIp: string;
			locale: import('$lib/i18n').Locale;
		}
	}

	interface Window {
		__nikgobPairHash?: string;
	}
}

export {};
