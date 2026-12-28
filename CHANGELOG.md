# Changelog

## [0.2.1] - 2026-12-25

### Fixed
- Copy: the last write of each file was never flushed (tokio writes on a
  background thread), so a write error at the end of a file went unseen
  and a cross-device move then deleted the source. The copy now flushes
  and fails on that error, and the move keeps the source.
- A failed cross-device move, or a failed folder copy, left a half-copied
  tree at the destination; it is removed.
- Copy, move, trash and restore batches that failed part-way returned only
  an error and dropped the undo record for the items already done. They
  now return what was done, with undo, plus the error; the job strip shows
  the job as failed.
- Files moved into the open folder from elsewhere did not appear until a
  reload, and files moved out stayed listed: inotify's one-sided rename
  events were treated as modifications of unknown or vanished rows.
- New File could truncate a file that appeared after the name was chosen;
  it now refuses to overwrite.

### Changed
- Repository, About box and Help → Documentation point at
  https://github.com/dcosnet/runar.
- Docs match the build: the binary links only libc/libm/libgcc_s (not
  "no shared libraries"), needs Rust 1.85+, and a fully static musl build
  cannot open a window. README screenshot text and TODO comments replaced;
  QUICKSTART installs to `/usr/bin`; the blog post's
  status section reflects 0.2.
- Seven new tests (partial failures, watcher renames with real inotify,
  row removal); 176 tests.

## [0.2.0] - 2026-12-18

Merge of the two lines developed in parallel since 0.1.0 (base 820ba8e):
the latest-to-push working copy (file operations, tabs, dialogs) and the
MASTERSONGIT line (self-contained MIME handling, no xdg).

### Added
- File operations with a jobs/progress strip: cut, copy, paste, paste into
  folder, rename, new folder / file / from template, move to trash, restore,
  delete permanently, undo and redo.
- Tabs (Ctrl+T, Ctrl+W, Ctrl+Tab), each keeping its own history and selection.
- Dialogs: properties with a permissions editor, Open With…, select by
  pattern, bookmarks editor, preferences (`prefs.toml`), keyboard shortcuts.
- Ticker menus driven by keyboard (F10, Shift+F10, arrows, Enter) as well as
  mouse; right-click menus for entries, empty space and tabs.
- Multi-selection (Ctrl/Shift click, Shift+arrows), icon view, zoom, sort
  options.
- Pathbar accepts `~` / `~/…` and ignores surrounding whitespace.
- Ctrl+R reload (advertised in the View menu, bound now).

### Changed
- MIME types and default handlers are self-contained: `/etc/mime.types` plus
  a compiled-in table, env-var + binary chains per category, executable-bit
  fallback. No `xdg-open`, no shared-mime-info, no `open` crate.
- "Open in Terminal" with the terminal preference on `auto` uses `$TERMINAL`,
  then rs-mrxvt → mrxvt → urxvt → ghostty → alacritty → tabby → guake.
- Help → Documentation opens through the browser chain (`$BROWSER` → firefox
  → …) instead of xdg-open.
- inotify updates are incremental: created / modified / renamed entries are
  re-stat'd and upserted in place instead of rescanning the whole folder.
- About box shows the crate version.

### Fixed
- Bookmark drag hover: an out-of-order exit from the previous row no longer
  clears the hover on the newly entered row.
- Files created during a scan are not listed twice.
- Watch events for paths outside the current folder are ignored.
