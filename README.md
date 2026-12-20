# luwe-files

`luwe-files` is the file manager of the LUWE desktop. Its ordinary entry is a
Rust + GTK 4 application that browses local directories, searches names in the
current directory, copies and moves files, manages the trash, and prepares
verified local-directory handoffs for opening a terminal.

## Where it sits

- Opened from the shell in a verified graphical login. Each window owns its
  navigation history, query, selection, and job list; active jobs keep
  progress, cancellation, and per-item results.
- File content and access permissions belong to the filesystem or the remote
  provider; the file manager shows what those sources actually report.
- Opening files and "open with" use GTK/GIO MIME and desktop-entry choices.
- The design boundary for volume enumeration and mounting is
  `luwe-services`. The current repository verifies local volume instances from
  `/proc/self/mountinfo` and does not yet speak a `luwe-services` IPC.
- The design boundary for opening a terminal is `luwe-session` (C-129/C-130).
  The repository contains a replaceable handoff adapter and a scripted Session
  fixture; the real Session IPC is not integrated.
- Granting a selected object to a confined application through
  `xdg-desktop-portal-luwe` remains a design target; document-grant browsing is
  rejected rather than treated as local directory access.

## Build and run

Requirements: Rust 1.88 or newer, GTK 4.8 development headers, and
`pkg-config`.

```sh
cargo build --locked
cargo run --locked -- --path /path/to/directory
cargo run --locked -- --demo list-properties --width 1120 --height 700
```

`--demo <name>` loads a deterministic fixture for visual checks: for example
`list-properties`, `narrow`, `narrow-sidebar`, `narrow-properties`, `grid`,
`search-prefix`, `search-no-match`, `empty`, `conflict`, `jobs-partial`,
`jobs-cancelled`, `trash`, `network`, `network-error`,
`network-no-provider`, `handoff-pending`, `handoff-cancelled`,
`handoff-unknown`, `bookmark-save-fail`, and `pref-save-fail`. Run
`cargo run -- --help` for all options.

Demo scenarios and the GTK self-check use temporary local fixtures. Network
scenarios use `MemoryNetworkProvider`; handoff scenarios use `ScriptedSession`
over the adapter interface. They are test fixtures, not live integrations.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
xvfb-run -a cargo test --locked --workspace
xvfb-run -a cargo run --locked -- --self-check
```

## Source map

- `src/browse.rs`, `src/sort.rs`, `src/selection.rs` — window-owned directory
  listing, prefix filter, view/sort/hidden preferences and stable selection.
- `src/actions.rs` — the shared Files action-permission model used by menus and
  toolbar state.
- `src/location.rs`, `src/filesystem/` — location identity, local directory
  reads and volume-instance verification, change watching, guarded local
  preview reads, and the replaceable network-provider registry with its
  in-memory fixture.
- `src/jobs/` — copy/move preflight, conflict decisions, progress, cancellation
  cleanup, partial results, and cross-volume verification.
- `src/bookmarks.rs`, `src/prefs.rs`, `src/properties.rs`, `src/trash.rs` —
  per-user bookmarks and preferences, properties, and home/external-volume
  trash scopes.
- `src/handoff.rs` — directory handoff adapter with the semantic fields for
  C-129 and the dispatch/cancel/query reconciliation for C-130 over a
  replaceable Session interface (`ScriptedSession` is the test fixture).
- `src/menu.rs` — target-specific menus and explicit drag-and-drop decisions.
- `src/ui/` — GTK 4 window assembly, rendering, collection interactions,
  dialogs, focus restoration, and the `--self-check` fixture.

## Design intent

- Keep results tied to the current location: a late answer for a previous
  directory never restores an old selection or becomes the target of the
  current job.
- Treat copy and move as jobs with a conflict list and committed items. A
  cancel stops only the uncommitted part, and a cross-volume move removes the
  source only after the target is complete.
- Show one directory in list and grid with the same sort order and the same
  hidden-files switch, and keep bookmarks as entries that grant no access.
- Search names in the current directory first. Index-backed search is not part
  of the first version.

## What it will not do

- Interpret a path as a command, or widen a single-file grant into directory
  access.
- Delete permanently without the trash, or remove a source that a cross-volume
  copy or move has not fully committed.
- Run a job from a drag whose action was not chosen or whose target is invalid,
  or bypass current permissions with bookmarks, cached thumbnails, or an old
  directory listing.
- Provide a tree view, dual panes, full-text or cross-directory search, batch
  rename, archive integration, permission or owner changes, or active network
  discovery and mounting in the first version.

## Status

The first implementation is present: a Rust + GTK 4 desktop application with
unit tests and a GTK interaction self-check. The target behavior is the frozen
design at `tsic/lume-design@0a9751a333a713cf2a57bf48f21cddc9768f66fd` under
`luwe-files/` (C-13, C-14, C-28, C-120–C-130 and M-7; AC-11, AC-12, AC-28,
AC-38, AC-39 and AC-120–AC-130). The authoritative behavior remains the design
in the project design repository (`tsic/lume-design`, private; ask a
maintainer for access), under `luwe-files/`:

- `01-scope.md` — position, goals, in-scope and out-of-scope work, forbidden
  behavior.
- `design/contracts.md` and `design/modules.md` — the external contracts and
  module responsibilities.
- `usage/scenarios.md` and `usage/prototype.md` — how browsing, search, copy
  and move, the trash, and the directory handoff are expected to behave.
- `verification/criteria.md` and `verification/uat.md` — the criteria and user
  acceptance steps that would settle whether it works.

What the ordinary local entry can do now:

- Browse local directories with breadcrumbs, address editing, history,
  prefix search, list/grid views with shared sort and hidden-file state,
  selection preservation, bookmarks, properties, target-specific menus, drag
  actions with explicit confirmation, and home/external-volume trash.
- Run copy and move jobs with conflict decisions, progress, per-item results,
  cancellation cleanup, explicit no-overwrite behavior, complete target
  verification, and source preservation when identity or permissions change.
- Apply one Files permission model across toolbar and menus, verify volume
  generations and network disconnects while watching, and expose real image
  previews when readable (falling back to type icons).
- Prepare C-129 semantic handoff requests and reconcile dispatch/cancel/query
  over the adapter interface, including repeated activation and unknown first
  dispatch handling.

What is currently exercised only through fixtures or replaceable adapters:

- `ScriptedSession` for directory handoff; the real `luwe-session` IPC is
  still pending integration.
- `MemoryNetworkProvider` for remote-directory browsing; no live SMB/SFTP
  provider is bundled.
- `LocalPreviewAccess` with local files for previews; an external thumbnail
  index is not wired yet.
- `/proc/self/mountinfo` volume-instance verification; enumerating/mounting
  volumes through `luwe-services` is pending.

## Known integration gaps

- The Session IPC dispatcher for directory handoff is not published yet; the
  adapter is implemented against the C-129/C-130 semantic fields and verified
  with scripted Session fixtures.
- Thumbnail generation depends on an index/preview provider. Without it, or
  when reading is revoked, items fall back to type icons.
- Network locations use the provider registry and fixture providers in this
  repository until the network provider integration is available.
- Volume discovery, mounting, and removable-device notifications through
  `luwe-services` are not integrated; the current watcher verifies the
  `/proc/self/mountinfo` instance of the already-mounted local path.
- Document-grant access through `xdg-desktop-portal-luwe` is not browseable in
  this version and is rejected as non-local input to handoff.
- Locale date formatting uses `luwe-sdk-locale` when its runtime data is
  installed at `/usr/share/luwe-sdk/data`; otherwise it falls back to the
  session's libc local-time format.
- `luwe-sdk` and `luwe-sdk-locale` are pinned to unpublished git revision
  `94ce67102f3f38a12a32e86ea3f7796190c003b8` until packages are released.

## Contributing

There is no contribution guide, release process, or security policy published
yet; open an issue here for now. No license has been declared.
