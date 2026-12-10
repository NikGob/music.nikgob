<script lang="ts" module>
	export interface Toast {
		id: number;
		text: string;
		action?: { label: string; href: string };
	}
</script>

<script lang="ts">
	import { fly } from 'svelte/transition';
	import { prefersReducedMotion } from 'svelte/motion';

	let {
		toast,
		ondismiss,
		duration = 4000
	}: { toast: Toast | null; ondismiss: () => void; duration?: number } = $props();

	$effect(() => {
		if (!toast) return;
		const ms = toast.action ? duration + 2000 : duration;
		const timer = setTimeout(ondismiss, ms);
		return () => clearTimeout(timer);
	});
</script>

<div class="region" role="status" aria-live="polite">
	{#if toast}
		{#key toast.id}
			<div
				class="snackbar"
				transition:fly|global={{ y: prefersReducedMotion.current ? 0 : 24, duration: 260, opacity: 0 }}
			>
				<span class="text">{toast.text}</span>
				{#if toast.action}
					<a
						class="action state"
						href={toast.action.href}
						target="_blank"
						rel="noopener noreferrer">{toast.action.label}</a
					>
				{/if}
			</div>
		{/key}
	{/if}
</div>

<style>
	.region {
		position: fixed;
		inset-inline: 0;
		bottom: calc(16px + var(--safe-bottom));
		z-index: 50;
		display: flex;
		justify-content: center;
		padding-inline: calc(16px + var(--safe-left)) calc(16px + var(--safe-right));
		pointer-events: none;
	}

	.snackbar {
		display: flex;
		align-items: center;
		gap: 8px;
		min-block-size: 48px;
		max-inline-size: 560px;
		padding: 6px 8px 6px 16px;
		border-radius: 16px;
		background: var(--md-inverse-surface);
		color: var(--md-inverse-on-surface);
		box-shadow:
			0 6px 20px rgb(0 0 0 / 0.22),
			0 2px 6px rgb(0 0 0 / 0.14);
		font-size: 0.875rem;
		font-weight: 500;
		pointer-events: auto;
	}

	.snackbar:not(:has(.action)) {
		padding-inline-end: 16px;
	}

	.text {
		padding-block: 8px;
	}

	.action {
		flex: none;
		display: inline-flex;
		align-items: center;
		min-block-size: 40px;
		padding: 0 14px;
		border-radius: var(--shape-full);
		color: var(--md-inverse-primary);
		font-weight: 650;
	}
</style>
