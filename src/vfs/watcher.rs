//! Real-time directory monitoring via `notify` (inotify on Linux).
//!
//! `notify`'s watcher calls back on its own internal thread, so we bridge
//! those callbacks into a `tokio::sync::mpsc::UnboundedSender`. The iced
//! UI holds the receiving end in a subscription and applies each event to
//! the listing (`handle_watch_event` in `src/ui/mod.rs`).

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::UnboundedSender;

/// A filesystem change relevant to the currently displayed directory.
#[derive(Debug, Clone)]
pub enum WatchEvent {
    Created(PathBuf),
    Removed(PathBuf),
    Modified(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
    /// Emitted when the watch itself hits an error (e.g. watched dir was
    /// deleted out from under us, or an unmounted network share dropped).
    WatchError(String),
}

/// Owns the live `notify` watcher. Dropping this stops the watch, so the
/// caller must keep it alive (e.g. store it alongside the active tab/pane
/// state) for as long as the directory should be monitored.
pub struct DirWatcher {
    _inner: RecommendedWatcher,
    #[allow(dead_code)]
    pub path: PathBuf,
}

/// Begin watching `path` (non-recursively — each open pane watches only
/// its own directory, so navigating into a subdirectory spins up a new
/// watcher for that path and drops the old one).
pub fn watch_directory(
    path: &Path,
    tx: UnboundedSender<WatchEvent>,
) -> notify::Result<DirWatcher> {
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
        match res {
            Ok(event) => {
                for mapped in map_event(event) {
                    // Receiver may have been dropped (pane closed); ignore.
                    let _ = tx.send(mapped);
                }
            }
            Err(e) => {
                let _ = tx.send(WatchEvent::WatchError(e.to_string()));
            }
        }
    })?;

    watcher.watch(path, RecursiveMode::NonRecursive)?;

    Ok(DirWatcher {
        _inner: watcher,
        path: path.to_path_buf(),
    })
}

fn map_event(event: Event) -> Vec<WatchEvent> {
    match event.kind {
        EventKind::Create(_) => event
            .paths
            .into_iter()
            .map(WatchEvent::Created)
            .collect(),
        EventKind::Remove(_) => event
            .paths
            .into_iter()
            .map(WatchEvent::Removed)
            .collect(),
        EventKind::Modify(notify::event::ModifyKind::Name(notify::event::RenameMode::Both)) => {
            // Both halves of a rename, paths [from, to]. inotify sends
            // this after the separate From and To halves (mapped below).
            if event.paths.len() == 2 {
                vec![WatchEvent::Renamed {
                    from: event.paths[0].clone(),
                    to: event.paths[1].clone(),
                }]
            } else {
                event.paths.into_iter().map(WatchEvent::Modified).collect()
            }
        }
        // A file moved in from another folder only produces the To half:
        // to us it is new. For a rename inside the folder the Both event
        // follows and renames the row; the upsert from this one replaces
        // it by path, so nothing is listed twice.
        EventKind::Modify(notify::event::ModifyKind::Name(notify::event::RenameMode::To)) => {
            event.paths.into_iter().map(WatchEvent::Created).collect()
        }
        // The From half (also a file moved out of the folder) stays a
        // Modified: the re-stat finds it gone and drops the row, while a
        // rename inside the folder has already moved the row by then.
        EventKind::Modify(_) => event
            .paths
            .into_iter()
            .map(WatchEvent::Modified)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{ModifyKind, RenameMode};

    fn rename(mode: RenameMode, paths: &[&str]) -> Event {
        let mut ev = Event::new(EventKind::Modify(ModifyKind::Name(mode)));
        for p in paths {
            ev = ev.add_path(PathBuf::from(p));
        }
        ev
    }

    #[test]
    fn moved_in_half_is_a_creation() {
        let out = map_event(rename(RenameMode::To, &["/d/new"]));
        assert!(matches!(out.as_slice(), [WatchEvent::Created(p)] if p == Path::new("/d/new")));
    }

    #[test]
    fn moved_out_half_is_restatted() {
        let out = map_event(rename(RenameMode::From, &["/d/old"]));
        assert!(matches!(out.as_slice(), [WatchEvent::Modified(p)] if p == Path::new("/d/old")));
    }

    /// Real inotify: a file moved in arrives as Created, one moved out as
    /// a Modified of a path that no longer exists.
    #[tokio::test]
    async fn real_moves_in_and_out() {
        let base = std::env::temp_dir().join(format!(
            "runar-watch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let watched = base.join("watched");
        let outside = base.join("outside");
        std::fs::create_dir_all(&watched).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("in.txt"), b"x").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _w = watch_directory(&watched, tx).unwrap();

        std::fs::rename(outside.join("in.txt"), watched.join("in.txt")).unwrap();
        std::fs::rename(watched.join("in.txt"), outside.join("back.txt")).unwrap();

        let mut events = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        while events.len() < 2 {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(ev)) => events.push(ev),
                _ => break,
            }
        }
        let target = watched.join("in.txt");
        assert!(
            matches!(&events[..], [WatchEvent::Created(a), WatchEvent::Modified(b)] if *a == target && *b == target),
            "got {events:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn paired_rename_keeps_both_paths() {
        let out = map_event(rename(RenameMode::Both, &["/d/a", "/d/b"]));
        assert!(matches!(
            out.as_slice(),
            [WatchEvent::Renamed { from, to }] if from == Path::new("/d/a") && to == Path::new("/d/b")
        ));
    }
}
