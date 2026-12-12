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
type Destination = { offset: number } | { position: Position };

interface ReadIntent {
	offset?: number;
	/** The scroll position to preserve while resolving an anchor or committing a window. */
	scrollTop?: number;
}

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
	let indicatorTop = $state(0);
	let measuredTop = 0;
	let intent: ReadIntent | undefined;
	let lastOffset: number | undefined;
	// If scrolling overtakes an anchor read, even a covered range still needs the new version.
	let needsRefresh = false;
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
		measuredTop = scroll?.scrollTop ?? 0;
		const relative =
			scroll && region ? measuredTop - listTop(scroll, region) : 0;
		indicatorTop = Math.max(0, relative);
		if (!scroll || !region || !total) return { start: 0, end: 1 };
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

	function positionAtScroll(): Position {
		const scope = route?.scope ?? getRoute().scope;
		const { scroll, region } = getElements();
		const scrollTop = scroll?.scrollTop ?? 0;
		if (!scroll || !region || !listing.total) return { scope, scrollTop };
		const relative = scrollTop - listTop(scroll, region);
		if (relative < 0) return { scope, scrollTop };
		const rank = Math.floor(relative / DOCUMENT_ROW_PITCH);
		return {
			scope,
			id: listing.documents[rank - listing.offset]?.id ?? null,
			rank: Math.min(listing.total - 1, rank),
			withinRow: relative - rank * DOCUMENT_ROW_PITCH,
		};
	}

	function scrolledFrom(top: number) {
		const { scroll } = getElements();
		if (!scroll || scroll.scrollTop === top) return false;
		// Clamping due to layout is not a newer scroll position to preserve.
		return (
			scroll.scrollTop !==
			Math.min(top, scroll.scrollHeight - scroll.clientHeight)
		);
	}

	function capture(): Position {
		return retryPosition &&
			intent?.scrollTop !== undefined &&
			!scrolledFrom(intent.scrollTop)
			? retryPosition
			: positionAtScroll();
	}

	function clearIntent() {
		intent = undefined;
		loading = false;
	}

	function cancel() {
		clearIntent();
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
		if (intent?.scrollTop !== undefined) return;
		range = measure(listing.total);
		if (!route || paused() || !listing.total || error) {
			clearIntent();
			return;
		}
		const buffer = prefetch ? OVERSCAN : 0;
		const wantedStart = Math.max(0, range.start - buffer);
		const wantedEnd = Math.min(listing.total, range.end + buffer);
		if (
			!needsRefresh &&
			listing.offset <= wantedStart &&
			listing.offset + listing.documents.length >= wantedEnd
		) {
			// Remeasuring doesn't cancel an in-flight prefetch for the same view.
			if (prefetch || !intent) clearIntent();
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
		if (intent?.offset === offset) return;
		if (!needsRefresh && lastOffset === offset) {
			clearIntent();
			return;
		}
		void move(route, { offset });
	}

	async function move(target: RouteListing, destination: Destination) {
		let offset = 'offset' in destination ? destination.offset : undefined;
		let position = 'position' in destination ? destination.position : undefined;
		const numeric = offset !== undefined;
		const pending: ReadIntent = (intent = { offset });
		const active = () =>
			intent === pending && isCurrent(target) && (!numeric || !paused());
		try {
			let result = needsRefresh ? target.listing : listing;
			if (offset !== undefined) {
				loading = true;
				result = await read(target, offset);
				if (!active()) return;
				if (result.version !== listing.version) {
					const top = positionAtScroll();
					// A deep jump with no loaded top row keeps its numeric position.
					if ('rank' in top && top.id !== null) {
						position = top;
						needsRefresh = true;
					}
				}
			}

			pending.scrollTop = getElements().scroll?.scrollTop ?? 0;
			let rank = 0;
			if (position && 'rank' in position && result.total > 0) {
				const { id: documentId } = position;
				const index =
					documentId === null
						? position.rank - result.offset
						: result.documents.findIndex(({ id }) => id === documentId);
				if (index >= 0 && index < result.documents.length) {
					rank = result.offset + index;
				} else {
					loading = true;
					result = await read(target, position.rank, position.id);
					// The scrollbar can move before its scroll event is delivered.
					if (!active() || updateIfScrolled()) return;
					rank = result.offset;
					offset = undefined;
				}
			}

			current = result;
			needsRefresh = false;
			lastOffset = offset;
			// Let the DOM apply the new height before setting scrollTop or reading its clamp.
			await tick();
			if (!active()) return;
			const { scroll, region } = getElements();
			if (scroll && region && position) {
				if ('scrollTop' in position) scroll.scrollTop = position.scrollTop;
				else {
					scroll.scrollTop =
						result.total > 0
							? listTop(scroll, region) +
								rank * DOCUMENT_ROW_PITCH +
								position.withinRow
							: 0;
				}
			}
			intent = undefined;
			retryPosition = undefined;
			update(false);
		} catch (problem) {
			if (!active()) return;
			clearIntent();
			error = describeError(problem);
		}
	}

	function restore(position: Position) {
		const target = route;
		if (!target || target.scope !== position.scope) return;
		cancel();
		retryPosition = position;
		return move(target, { position });
	}

	function updateIfScrolled() {
		if (intent?.scrollTop !== undefined) {
			if (!scrolledFrom(intent.scrollTop)) return false;
			cancel();
		} else if ((getElements().scroll?.scrollTop ?? 0) === measuredTop)
			return false;
		update();
		return true;
	}

	$effect.pre(() => {
		const next = getRoute();
		untrack(() => {
			if (route?.listing === next.listing && route.scope === next.scope) return;
			const sameScope = route?.scope === next.scope;
			// Capture against the old geometry; don't replace a deep window with the seed.
			const position =
				route && (sameScope ? capture() : { scope: next.scope, scrollTop: 0 });
			needsRefresh = sameScope && listing.version !== next.listing.version;
			route = next;
			lastOffset = undefined;
			if (!sameScope) current = next.listing;
			if (position) void restore(position);
		});
	});

	$effect(() => {
		const { scroll, region, controls } = getElements();
		if (!scroll || !region || !controls) return;
		const observer = new ResizeObserver(() => update(false));
		observer.observe(scroll);
		observer.observe(controls);
		scroll.addEventListener('scroll', updateIfScrolled, { passive: true });
		untrack(() => update(false));
		return () => {
			observer.disconnect();
			scroll.removeEventListener('scroll', updateIfScrolled);
		};
	});

	$effect(() => () => {
		intent = undefined;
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
		updateIfScrolled();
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
		get indicatorTop() {
			return indicatorTop;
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
			lastOffset = undefined;
			if (retryPosition) void restore(retryPosition);
			else update();
		},
		onkeydown,
	};
}
