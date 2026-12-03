/** Formats an ISO timestamp for display, in the user's locale. */
export function formatTimestamp(iso: string): string {
	return new Intl.DateTimeFormat(undefined, {
		dateStyle: 'medium',
		timeStyle: 'short',
	}).format(new Date(iso));
}

/** Shortens an id to its first `length` characters, ellipsised. */
export function shortenId(id: string, length = 8): string {
	return id.length <= length ? id : `${id.slice(0, length)}…`;
}

/**
 * A document's display name: the imported basename, or a stable placeholder
 * while its membership record is still arriving.
 */
export function documentName(id: string, name: string | null): string {
	return name ?? `Document ${shortenId(id)}`;
}
