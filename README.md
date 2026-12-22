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
cargo run --locked -- --demo list-properties --theme dark
cargo run --locked -- --demo narrow --width 360 --height 620 --high-contrast
```

`--demo <name>` loads a deterministic fixture for visual checks: for example
`list-properties`, `narrow`, `narrow-sidebar`, `narrow-properties`, `grid`,
`search-prefix`, `search-no-match`, `empty`, `conflict`, `jobs-partial`,
`jobs-cancelled`, `trash`, `network`, `network-error`,
`network-no-provider`, `network-panel`, `context-menu`, `drop`,
`address-edit`, `new-folder-error`, `empty-trash`, `handoff-pending`,
`handoff-cancelled`, `handoff-unknown`, `handoff-directory-changed`,
`handoff-volume-unmounted`, `bookmark-save-fail`, `pref-save-fail`,
`presentation-fixture`, `primary-button-enabled`, and
`primary-button-disabled`. Run `cargo run -- --help` for all options.

Presentation flags expose the C-131/C-132 states to visual checks: `--theme
light|dark`, `--high-contrast`, `--reduced-transparency`, `--no-compositing`,
`--no-blur`, `--no-shadow`, `--no-outer-rounding`, and
`--material-contrast-insufficient`. `--fixture-capabilities` is the explicit
TC-tech-132 injection entry for available, unavailable and unknown values of
`blur`, `material_contrast`, `shadow` and `outer_rounding`, including
per-surface `titlebar.*` / `popup.*` keys. The resolved presentation feeds the
shared 26H2 roles and fallbacks into `src/ui/theme.rs`; high contrast uses
system GTK color roles and square geometry. Live high contrast first requests
the host palette (`gtk-interface-contrast` when writable, otherwise
`gtk-theme-name = HighContrast`) and then reads back the colors GTK actually
resolves; if neither the writes nor the host palette produce the HighContrast
Highlight/HighlightText pair, Files installs an explicit HighContrast
named-color set above the theme and removes it when high contrast is
withdrawn. Withdrawing also releases Files's own GTK palette overrides with
`reset_property` instead of writing the old values back, so the host palette
source can resume updating the same window. The GTK palette test guards and
withdrawal cleanup release their overrides the same way, leaving no
application-level source pinned for later tests in the same process. Unknown
capabilities never force a fallback or enable material,
missing blur alone keeps available shadows, and unavailable blur or material
contrast switch only the affected surface to an opaque solid. This first
release renders opaque surfaces throughout, which C-132 permits. The capture
manifest records injected inputs and flags. To read the desktop directly,
run `cargo run --locked -- --print-presentation` alone in the graphical session.
It prints one snapshot from the desktop observer and exits. Both surfaces
report unknown blur and material contrast, with unknown shadow and outer
rounding. `None` means a missing reading. The opaque flags describe forced
fallbacks. A false flag does not imply visible translucency.

`primary-button-enabled` and `primary-button-disabled` are the isolated
TC-tech-131 fixture host. They use the same dialog button and adjacent-reason
path as ordinary Files dialogs, with the label 「应用测试值」, a symbolic icon,
and a fixture-local activation counter only; they do not change the 「创建」
dialog or touch the filesystem from the action.

Demo scenarios and the GTK self-check use temporary local fixtures. Network
scenarios use `MemoryNetworkProvider`; handoff scenarios use `ScriptedSession`
over the adapter interface. They are test fixtures, not live integrations.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
xvfb-run -a cargo test --locked --workspace
GDK_BACKEND=x11 xvfb-run -a cargo run --locked -- --self-check
scripts/capture-screenshots.sh target/screenshots
```

The self-check runs in its own process even with Files open. Use the Xvfb
command above inside Wayland sessions too. Synthetic clicks lack a Wayland
input serial and a compositor can dismiss the test popover. Check stdout for
wide and narrow GTK allocations (logical pixels), the light and dark fixture
counters (one after the enabled click and still one after the disabled click),
and the final `luwe-files self-check ok` with exit status zero.

`scripts/capture-screenshots.sh` builds the current head, runs each scenario
under Xvfb with Openbox and Xcompmgr, crops the rendered window, and writes
`manifest.tsv` with the full commit SHA, scenario, viewport, theme, capability
state, input source (`formal-default`, `cli-flag` or
`fixture-capabilities`), explicit flags and image name. It requires `xvfb-run`,
`openbox`, `xcompmgr`, `xdotool` and ImageMagick.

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
unit tests and a GTK interaction self-check. The visual and material states
follow the frozen design at
`tsic/lume-design@0413edcd4f4ebae93d97cb7844f117cb64a1e7fc` under
`luwe-files/` (C-13, C-14, C-28, C-120–C-133 and M-7; AC-11, AC-12, AC-28,
AC-38, AC-39, AC-120–AC-134 and TC-tech-131/132/133). The authoritative behavior
remains the design in the project design repository (`tsic/lume-design`,
private; ask a maintainer for access), under `luwe-files/`:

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
- Apply the shared 26H2 control and surface roles for light, dark, high
  contrast, reduced transparency, missing compositing, missing blur or shadow,
  missing outer rounding and insufficient material contrast without changing
  the current selection, focus or job state.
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
- The shared switch uses `luwe-sdk`'s `bind_switch` state labels (`开/关` for
  Chinese, SDK `On/Off` fallback otherwise). `luwe-sdk` and `luwe-sdk-locale`
  are pinned to git revision
  `5dc3e3f41f100e2b8874b2e9d2e42346691e088a` until packages are released.
- Reduced-motion page states are deferred to TSI-5422, and the optional
  icon-binding entry for `Button` and `NavigationItem` (C-52/C-133) is deferred
  to TSI-5423. Files keeps the existing text/icon composition without
  overriding shared styles.
- The four decorative capabilities (blur, shadow, outer rounding and material
  contrast) are unknown at the ordinary entry, as C-132 requires; their
  readable/unavailable values are injected only by explicit fixtures, and
  unknown values neither force fallback nor enable material.

## Contributing

There is no contribution guide, release process, or security policy published
yet; open an issue here for now. No license has been declared.
