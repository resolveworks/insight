// Mock for $app/navigation
import { vi } from 'vitest';

export const goto = vi.fn();
export const invalidate = vi.fn<typeof import('$app/navigation').invalidate>(
	async () => {},
);

export const snapshot = vi.fn();

export const afterNavigate = vi.fn();
