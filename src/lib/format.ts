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

/** A byte count in binary units, with the largest unit that keeps it readable. */
export function formatBytes(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes < 0) {
		throw new Error(`Cannot format ${bytes} bytes`);
	}
	const units = ['B', 'KB', 'MB', 'GB', 'TB'];
	let value = bytes;
	let unit = 0;
	while (value >= 1024 && unit < units.length - 1) {
		value /= 1024;
		unit += 1;
	}
	const rounded =
		unit === 0 || value >= 10 ? `${Math.round(value)}` : value.toFixed(1);
	return `${rounded} ${units[unit]}`;
}

/** The name of a document's units, singular or plural. */
export function unitKindLabel(
	kind: 'page' | 'slide' | 'sheet',
	total: number,
): string {
	const name = kind === 'page' ? 'page' : kind === 'slide' ? 'slide' : 'sheet';
	return total === 1 ? name : `${name}s`;
}

/** A document's unit count with its kind, e.g. "12 pages" or "3 slides". */
export function formatUnitCount(units: {
	kind: 'page' | 'slide' | 'sheet';
	total: number;
}): string {
	return `${units.total} ${unitKindLabel(units.kind, units.total)}`;
}
