import { describe, it, expect, vi } from 'vitest';
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import type { ComponentProps } from 'svelte';
import ConversationSidebar from './ConversationSidebar.svelte';

const conversations = [
	{ id: 'c1', title: 'Climate research' },
	{ id: 'c2', title: 'Budget analysis' },
];

function renderSidebar(
	props: Partial<ComponentProps<typeof ConversationSidebar>> = {},
) {
	return render(ConversationSidebar, {
		props: {
			conversations,
			activeId: 'c1',
			onSelect: vi.fn(),
			onNew: vi.fn(),
			onDelete: vi.fn(),
			...props,
		},
	});
}

describe('ConversationSidebar', () => {
	it('marks the active conversation and lets the user select another', async () => {
		const user = userEvent.setup();
		const onSelect = vi.fn();
		renderSidebar({ onSelect });

		expect(
			screen.getByRole('button', { name: 'Climate research' }),
		).toHaveAttribute('aria-current', 'true');
		const budget = screen.getByRole('button', { name: 'Budget analysis' });
		expect(budget).not.toHaveAttribute('aria-current');
		await user.click(budget);
		expect(onSelect).toHaveBeenCalledWith('c2');
	});

	it('offers a new conversation without placeholder text when history is empty', async () => {
		const user = userEvent.setup();
		const onNew = vi.fn();
		renderSidebar({ conversations: [], activeId: null, onNew });

		expect(screen.queryByText('No conversations yet')).not.toBeInTheDocument();
		expect(screen.queryByRole('list')).not.toBeInTheDocument();
		await user.click(screen.getByRole('button', { name: 'New conversation' }));
		expect(onNew).toHaveBeenCalledOnce();
	});

	it('lets keyboard users delete a conversation only after confirming', async () => {
		const user = userEvent.setup();
		const onSelect = vi.fn();
		const onDelete = vi.fn();
		renderSidebar({ onSelect, onDelete });

		await user.tab();
		expect(
			screen.getByRole('button', { name: 'New conversation' }),
		).toHaveFocus();
		await user.tab();
		expect(
			screen.getByRole('button', { name: 'Climate research' }),
		).toHaveFocus();
		await user.tab();
		expect(
			within(screen.getAllByRole('listitem')[0]).getByRole('button', {
				name: 'Delete conversation',
			}),
		).toHaveFocus();
		await user.keyboard('{Enter}');

		const dialog = within(
			await screen.findByRole('dialog', { name: 'Delete conversation' }),
		);
		expect(
			dialog.getByText(
				'Delete "Climate research"? This conversation\'s history will be removed.',
			),
		).toBeInTheDocument();
		expect(onDelete).not.toHaveBeenCalled();
		expect(onSelect).not.toHaveBeenCalled();

		await user.click(
			dialog.getByRole('button', { name: 'Delete conversation' }),
		);
		expect(onDelete).toHaveBeenCalledWith('c1');
	});

	it('cancels deletion without asking the parent to delete', async () => {
		const user = userEvent.setup();
		const onDelete = vi.fn();
		renderSidebar({ onDelete });

		await user.click(
			screen.getAllByRole('button', { name: 'Delete conversation' })[0],
		);
		const dialog = within(
			await screen.findByRole('dialog', { name: 'Delete conversation' }),
		);
		await user.click(dialog.getByRole('button', { name: 'Cancel' }));

		expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
		expect(onDelete).not.toHaveBeenCalled();
	});
});
