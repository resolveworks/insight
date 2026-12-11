import { goto } from '$app/navigation';
import { page } from '$app/state';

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

/** Keep the Documents listing, including its filters, behind the file detail. */
export function followFromDocumentList(event: MouseEvent, href: string): void {
	if (!isNormalClick(event)) return;
	event.preventDefault();
	const { pathname, search, hash } = page.url;
	// The caller passes the href of a resolved route.
	// eslint-disable-next-line svelte/no-navigation-without-resolve
	void goto(href, { state: { documentListHref: pathname + search + hash } });
}
