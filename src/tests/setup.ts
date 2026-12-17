import { vi, afterEach } from 'vitest';
import { clearMocks } from '@tauri-apps/api/mocks';
import '@testing-library/jest-dom/vitest';

// jsdom ships the element but not the modal API; the webviews we target do.
HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
	this.open = true;
};
HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
	this.open = false;
	this.dispatchEvent(new Event('close'));
};

// jsdom doesn't implement popover activation or its toggle event.
function togglePopover(panel: HTMLElement, newState: 'open' | 'closed') {
	panel.dispatchEvent(Object.assign(new Event('toggle'), { newState }));
	panel.style.display = newState === 'open' ? 'block' : 'none';
}

document.addEventListener('click', (event) => {
	if (!(event.target instanceof Element)) return;
	const id = event.target
		.closest('button[popovertarget]')
		?.getAttribute('popovertarget');
	if (!id) return;
	const panel = document.getElementById(id)!;
	togglePopover(panel, panel.style.display === 'block' ? 'closed' : 'open');
});
HTMLElement.prototype.hidePopover = function () {
	togglePopover(this, 'closed');
};

// jsdom ships the element but not scrolling; the webviews we target do.
Element.prototype.scrollIntoView = function () {};

// Clear Tauri mocks after each test to prevent state leakage
afterEach(() => {
	clearMocks();
	vi.clearAllMocks();
});
