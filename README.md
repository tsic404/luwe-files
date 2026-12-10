# luwe-files

`luwe-files` is the file manager of the LUWE desktop. It browses local
directories, searches names in the current directory, copies and moves files,
manages the trash, and opens a terminal in the current directory.

## Where it sits

- Opened from the shell in a verified graphical login. Each window belongs to
  that login; navigation history, query, and selection belong to the window,
  and its job queue owns progress and conflict decisions.
- File content and access permissions belong to the filesystem or the remote
  provider; the file manager shows what those sources actually report.
- Enumerates and mounts volumes through `luwe-services`, opens files with
  applications chosen by the standard MIME and desktop-entry rules, and asks
  `luwe-session` to open `luwe-terminal` in a verified local directory.
- Grants a selected object to a confined application through
  `xdg-desktop-portal-luwe` without widening that application's access.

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

**Design only.** This repository contains no code, no build, no package, and no
release, so there is nothing to install or run yet. The authoritative behavior
is the design in the project design repository (`tsic/lume-design`, private;
ask a maintainer for access), under `luwe-files/`:

- `01-scope.md` — position, goals, in-scope and out-of-scope work, forbidden
  behavior.
- `design/contracts.md` and `design/modules.md` — the external contracts and
  module responsibilities.
- `usage/scenarios.md` and `usage/prototype.md` — how browsing, search, copy
  and move, the trash, and the directory handoff are expected to behave.
- `verification/criteria.md` and `verification/uat.md` — the criteria and user
  acceptance steps that would settle whether it works.

## Contributing

There is no contribution guide, test suite, release process, or security
policy published yet; open an issue here for now. No license has been declared.
