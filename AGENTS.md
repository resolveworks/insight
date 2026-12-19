# Insight — Local-First Research Agent

Tauri 2 desktop app: Rust backend (`crates/insight-core`, `src-tauri`), SvelteKit + Svelte 5 frontend, Tailwind 4.

## Responsibilities

Give each responsibility exactly one owner. Other components rely on that owner's guarantees. This applies equally to Insight's own components and upstream dependencies.

Attempt operations when needed and let actual failures surface where they occur. Investigate suspected upstream defects at the dependency boundary.

## Commands

Prerequisite: libclang for `mupdf-sys`'s bindgen (`clang` on Arch, `libclang-dev clang` on Debian/Ubuntu, Xcode command line tools on macOS, LLVM + `LIBCLANG_PATH` on Windows).

Run commands from the repository root:

```bash
pnpm install
pnpm tauri dev
pnpm tauri build

pnpm check
pnpm lint
cargo clippy --workspace --all-targets
cargo fmt --all --check
```

- **Worker worktrees:** Run targeted tests for the change. Do not run either full suite unless explicitly asked. For example, use `pnpm test:run <test-file>` for a frontend test or `cargo test -p insight-core --lib <test-name>` for a core unit test. A name filter on `cargo test --workspace` still builds the full workspace test targets.
- **Before landing on `main`:** Run `pnpm test:run` and `cargo test --workspace` on the combined changes and make sure both pass. Pre-commit runs lint, type, and format checks, but does not enforce this test requirement.

## State: who owns what

Rust owns storage truth. The frontend mirrors it and never merges entities into it.

- Route `load` functions own data (`+layout.ts` / `+page.ts` with `depends('app:…')`); components read `data`.
- A mutation the UI initiated re-reads by calling `invalidate(...)` after the command resolves.
- The only backend→frontend signals are changes the UI cannot derive: `collection-invalidated` (a peer changed a collection) and `pipeline-progress` (display, plus "this collection's pipeline went idle" → re-read the counts). They are consumed only in `src/lib/invalidation.ts`. Do not add per-write change events.
- The chat run is the one client-owned stream: `send_message` streams app-owned `ChatEvent`s over a Tauri `Channel` and the store applies them to its transcript. Rust normalizes both stored history and the live run into `TranscriptItem`s; the store owns the live item list and its lifecycle flags.

Adding data: if Rust knows it, it is a command read through a load. If it changes behind the UI's back, that is peer sync and rides the existing invalidation.

## Invariants the code does not state

- Collections are expected to contain tens of thousands of documents; design ingestion, indexing, storage, and sync for that scale.
- **milli is for discovery. iroh is for reading.** Use milli for browsing, counts and search. Open a known document, original, extraction or figure from iroh by ID or revision, without consulting the index or search coverage.
- iroh is authoritative for collection membership, originals and extractions. milli is a disposable local index. The indexing pipeline owns its consistency with local iroh data and reconciles it automatically on startup, after changes and on failure, without re-extracting. Storage mutations succeed independently of indexing.
- The UI communicates search coverage, synchronization progress and indexing limits to the user. The research agent investigates the available evidence. Insight preserves citation provenance.
- Documents browses and searches filenames in milli: one row per known collection member, independent of evidence availability. Research searches only active rows with indexed evidence for the selected revision. Index the complete canonical extraction; milli covers at most the first 65,536 token positions of a field; a document beyond that is marked `partially_indexed`, and its full extraction remains readable.
- A document's page count is derived from its canonical extraction's units, never stored.
- Conversations are local and never sync; collections sync fully, blobs included.
- The sharer and the person joining must be online together for the first sync. If it fails, reuse the invitation. Leave peer discovery and reconnection to iroh; don’t persist invitations or build a separate peer registry or retry loop.
- There is one stored shape: the one the current build writes. Nothing we persist or emit carries a compatibility contract. We're early stage with no users, so state written by an older build is not the app's problem — it gets re-imported or deleted by hand, not read, detected, or converted.
- A dependency's stored or wire format and stream semantics stop at the Rust boundary; the UI and its DTOs are app-owned.

## Conventions

- Rust: stdlib first, `tokio` (iroh requires it), `thiserror` error types (never `String` errors), doc comments on public items.
- Frontend: Svelte 5 runes, TypeScript. Tailwind 4 utilities; no `theme()` in component styles.
- Surface invalid state with a clear error.
- **Use consistent domain language.** Use the same terms in the UI and application code. Create, share, join and remove collections; share an invitation, import documents, and trash or restore them. Keep dependency terms (e.g. iroh's `DocTicket`) at the integration boundary. Name lower-level operations for what they actually do, such as deleting a collection's local conversations.
- Do not add a dependency for what the stdlib or the framework already does.
- rig: work from the local checkout at `~/Projects/rig` (tag `v0.46.0`, matching the crates.io dependency), its `AGENTS.md` and `examples/`. For other Rust dependencies prefer `cargo doc`, `cargo tree` and `~/.cargo/registry/src` over the web. Local references: `~/Projects/tauri`, `~/Projects/tauri-docs`, `~/Projects/kit`, `~/Projects/svelte`.
- Commit messages: conventional prefix (`refactor(chat): …`, `fix(ui): …`); integration merges are `merge: <topic>`.
- Documentation updates are out of scope unless explicitly requested.

## Testing

Trust upstream to test its documented behavior. Test Insight’s behavior at the dependency boundary; don’t add tests solely to verify that a dependency does what it documents.

Assert what a caller observes — return values, files written, what renders — through public interfaces. Never private helpers, internal state or call order: a refactor that changes no behaviour changes no test. Mock at the boundary (rig's test-utils model, temp directories for iroh/milli, `mockIPC` for Tauri commands), never our own code. No test-only APIs in production code, no smoke tests.

Frontend: Vitest + @testing-library/svelte + jsdom, tests co-located as `*.test.ts`, SvelteKit mocks in `src/tests/mocks/`. Rust: `#[tokio::test]` with its own temporary data directory per test.
