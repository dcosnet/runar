# Changelog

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
- Ctrl+R reload (advertised in the View menu but previously not bound).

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
