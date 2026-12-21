/**
 * The message of an error thrown by a command.
 *
 * Command errors arrive as `{ code, message }` objects rather than `Error`
 * instances.
 */
export function describeError(error: unknown): string {
	if (typeof error === 'object' && error !== null && 'message' in error) {
		return String(error.message);
	}
	return String(error);
}
