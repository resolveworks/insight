import { tick, untrack } from 'svelte';
import { listDocuments } from '#lib/api/document.js';
import { describeError } from '#lib/api/provider.js';
import type { DocumentWindow } from '#lib/types/documents.js';

export const DOCUMENT_WINDOW_SIZE = 80;
export const DOCUMENT_ROW_PITCH = 72;
const OVERSCAN = 5;
const WINDOW_STEP = 20;

interface RouteListing {
	scope: string;
	collectionId: string;
	includeTrashed: boolean;
	query: string;
	listing: DocumentWindow;
}

interface Elements {
	scroll: HTMLElement | undefined;
	region: HTMLElement | undefined;
	entry: HTMLElement | undefined;
	controls: HTMLElement | undefined;
}

type Position =
	| { scope: string; scrollTop: number }
	| { scope: string; id: string | null; rank: number; withinRow: number };

type Range = { start: number; end: number };

/** One route seed and one replaceable viewport window; never stitch catalog versions. */
export function createDocumentViewport(
	getRoute: () => RouteListing,
	getElements: () => Elements,
	paused: () => boolean,
) {
	let route: RouteListing | undefined;
	let current = $state.raw<DocumentWindow>();
	const listing = $derived(current ?? getRoute().listing);
	let range = $state.raw<Range>({ start: 0, end: 1 });
	let loading = $state(false);
	let error = $state<string | null>(null);
	let request: { offset: number } | undefined;
	let restoring: symbol | undefined;
	let retryPosition: Position | undefined;

	const start = $derived(Math.max(listing.offset, range.start - OVERSCAN));
	const end = $derived(
		Math.min(listing.offset + listing.documents.length, range.end + OVERSCAN),
	);
	const rows = $derived(
		end > start
			? listing.documents.slice(start - listing.offset, end - listing.offset)
			: [],
	);

	function listTop(scroll: HTMLElement, region: HTMLElement) {
		return (
			region.getBoundingClientRect().top -
			scroll.getBoundingClientRect().top -
			scroll.clientTop +
			scroll.scrollTop
		);
	}

	function measure(total: number): Range {
		const { scroll, region } = getElements();
		if (!scroll || !region || !total) return { start: 0, end: 1 };
		const relative = scroll.scrollTop - listTop(scroll, region);
		const start = Math.max(
			0,
			Math.min(total - 1, Math.floor(relative / DOCUMENT_ROW_PITCH)),
		);
		return {
			start,
			end: Math.min(
				total,
				Math.max(
					start + 1,
					Math.ceil((relative + scroll.clientHeight) / DOCUMENT_ROW_PITCH),
				),
			),
		};
	}

	function capture(): Position {
		const scope = route?.scope ?? getRoute().scope;
		const { scroll, region } = getElements();
		const scrollTop = scroll?.scrollTop ?? 0;
		if (restoring && retryPosition) return retryPosition;
		if (!scroll || !region || !listing.total) return { scope, scrollTop };
		const relative = scrollTop - listTop(scroll, region);
		if (relative < 0) return { scope, scrollTop };
		const rank = Math.min(
			listing.total - 1,
			Math.floor(relative / DOCUMENT_ROW_PITCH),
		);
		return {
			scope,
			id: listing.documents[rank - listing.offset]?.id ?? null,
			rank,
			withinRow:
				relative -
				Math.floor(relative / DOCUMENT_ROW_PITCH) * DOCUMENT_ROW_PITCH,
		};
	}

	function clearRequest() {
		request = undefined;
		loading = false;
	}

	function cancel() {
		clearRequest();
		restoring = undefined;
		retryPosition = undefined;
		error = null;
	}

	function read(target: RouteListing, offset: number, anchor?: string | null) {
		return listDocuments(
			target.collectionId,
			target.query.trim(),
			target.includeTrashed,
			offset,
			DOCUMENT_WINDOW_SIZE,
			anchor,
		);
	}

	function isCurrent(target: RouteListing) {
		const latest = getRoute();
		return target.listing === latest.listing && target.scope === latest.scope;
	}

	function update(prefetch = true) {
		if (restoring) return;
		range = measure(listing.total);
		if (!route || paused() || !listing.total || error) return;
		const buffer = prefetch ? OVERSCAN : 0;
		const wantedStart = Math.max(0, range.start - buffer);
		const wantedEnd = Math.min(listing.total, range.end + buffer);
		if (
			listing.offset <= wantedStart &&
			listing.offset + listing.documents.length >= wantedEnd
		) {
			clearRequest();
			return;
		}
		// Align nearby requests so thumb dragging and small scrolls can share an in-flight read.
		const offset = Math.min(
			Math.max(0, listing.total - DOCUMENT_WINDOW_SIZE),
			Math.max(
				0,
				Math.floor((range.start - WINDOW_STEP) / WINDOW_STEP) * WINDOW_STEP,
			),
		);
		if (request?.offset === offset) return;
		const pending = (request = { offset });
		const target = route;
		loading = true;
		void read(target, offset).then(
			(result) => {
				if (request !== pending || !isCurrent(target) || paused()) return;
				// Even when the version changed, publish only a complete window from this read.
				current = result;
				range = measure(result.total);
				clearRequest();
			},
			(problem) => {
				if (request !== pending || !isCurrent(target) || paused()) return;
				clearRequest();
				error = describeError(problem);
			},
		);
	}

	async function restore(position: Position) {
		const target = route;
		if (!target || target.scope !== position.scope) return;
		cancel();
		const move = (restoring = Symbol());
		const active = () => restoring === move && isCurrent(target);
		retryPosition = position;
		let rank = 0;
		if ('rank' in position && listing.total > 0) {
			const index =
				position.id === null
					? -1
					: listing.documents.findIndex(({ id }) => id === position.id);
			if (index >= 0) rank = listing.offset + index;
			else {
				loading = true;
				try {
					const result = await read(target, position.rank, position.id);
					if (!active()) return;
					current = result;
					rank = result.offset;
				} catch (problem) {
					if (!active()) return;
					error = describeError(problem);
				}
				loading = false;
			}
		}

		// Commit the new list height and controls before setting scrollTop (which clamps).
		await tick();
		if (!active()) return;
		const { scroll, region } = getElements();
		if (scroll && region) {
			if ('scrollTop' in position) scroll.scrollTop = position.scrollTop;
			else if (!error) {
				scroll.scrollTop =
					listing.total > 0
						? listTop(scroll, region) +
							rank * DOCUMENT_ROW_PITCH +
							position.withinRow
						: 0;
			}
		}
		restoring = undefined;
		if (!error) retryPosition = undefined;
		update(false);
	}

	$effect.pre(() => {
		const next = getRoute();
		untrack(() => {
			if (route?.listing === next.listing && route.scope === next.scope) return;
			// Take the anchor against the previous window and geometry, before the DOM changes.
			const position =
				route &&
				(route.scope === next.scope
					? capture()
					: { scope: next.scope, scrollTop: 0 });
			route = next;
			current = next.listing;
			if (position) void restore(position);
		});
	});

	$effect(() => {
		const { scroll, region, controls } = getElements();
		if (!scroll || !region || !controls) return;
		const onscroll = () => update();
		const observer = new ResizeObserver(onscroll);
		observer.observe(scroll);
		observer.observe(controls);
		scroll.addEventListener('scroll', onscroll, { passive: true });
		untrack(() => update(false));
		return () => {
			observer.disconnect();
			scroll.removeEventListener('scroll', onscroll);
		};
	});

	$effect(() => () => {
		request = undefined;
		restoring = undefined;
	});

	// A focused row can be evicted by mouse/keyboard scrolling or a new window.
	// Move focus to the list entry before removing the browser's focus target.
	$effect.pre(() => {
		const visible = range;
		const window = listing;
		const { region, entry } = getElements();
		const focused =
			region?.ownerDocument.activeElement?.closest('[aria-posinset]');
		const index = Number(focused?.getAttribute('aria-posinset')) - 1;
		if (
			region &&
			focused &&
			region.contains(focused) &&
			(index < visible.start ||
				index >= visible.end ||
				window.documents[index - window.offset]?.id !==
					focused.getAttribute('data-document-id'))
		) {
			entry?.focus({ preventScroll: true });
		}
	});

	function onkeydown(event: KeyboardEvent) {
		if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey)
			return;
		const { scroll } = getElements();
		if (!scroll || !listing.total) return;
		let top: number;
		switch (event.key) {
			case 'ArrowDown':
				top = scroll.scrollTop + DOCUMENT_ROW_PITCH;
				break;
			case 'ArrowUp':
				top = scroll.scrollTop - DOCUMENT_ROW_PITCH;
				break;
			case 'PageDown':
				top =
					scroll.scrollTop +
					Math.max(
						DOCUMENT_ROW_PITCH,
						scroll.clientHeight - DOCUMENT_ROW_PITCH,
					);
				break;
			case 'PageUp':
				top =
					scroll.scrollTop -
					Math.max(
						DOCUMENT_ROW_PITCH,
						scroll.clientHeight - DOCUMENT_ROW_PITCH,
					);
				break;
			case 'Home':
				top = 0;
				break;
			case 'End':
				top = scroll.scrollHeight;
				break;
			default:
				return;
		}
		event.preventDefault();
		scroll.scrollTop = Math.max(0, top);
		update();
	}

	return {
		get total() {
			return listing.total;
		},
		get rows() {
			return rows;
		},
		get start() {
			return start;
		},
		get visible() {
			return range;
		},
		get hasVisibleRows() {
			return (
				range.start < listing.offset + listing.documents.length &&
				range.end > listing.offset
			);
		},
		get loading() {
			return loading;
		},
		get error() {
			return error;
		},
		cancel,
		resume() {
			update(false);
		},
		capture,
		restore,
		reset() {
			void restore({ scope: getRoute().scope, scrollTop: 0 });
		},
		retry() {
			error = null;
			if (retryPosition) void restore(retryPosition);
			else update();
		},
		onkeydown,
	};
}
