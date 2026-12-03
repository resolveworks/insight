import { goto } from '$app/navigation';
import { page } from '$app/state';

export interface SourceOrigin {
	label: 'Back to conversation' | 'Back to documents';
	href: string;
}

/** A normal link remains copyable and can still be opened in a new tab. */
export function isNormalClick(event: MouseEvent): boolean {
	return (
		!event.defaultPrevented &&
		event.button === 0 &&
		!event.metaKey &&
		!event.ctrlKey &&
		!event.shiftKey &&
		!event.altKey
	);
}

/** This origin belongs only to the destination's history entry, not a trail. */
export function followSource(
	event: MouseEvent,
	href: string,
	label: SourceOrigin['label'],
): void {
	if (!isNormalClick(event)) return;
	event.preventDefault();
	const { pathname, search, hash } = page.url;
	const origin: SourceOrigin = { label, href: pathname + search + hash };
	// The caller passes the href of a resolved route.
	// eslint-disable-next-line svelte/no-navigation-without-resolve
	void goto(href, { state: { sourceOrigin: origin } });
}

export function sourceOrigin(state: App.PageState): SourceOrigin | null {
	return state.sourceOrigin ?? null;
}
