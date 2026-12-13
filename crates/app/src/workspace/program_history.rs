//! The programs that closed, with when: the history menu's program history.
//!
//! The Explorer History Menu mod scans the programs that run with a window every few seconds; a
//! program that ran at one scan and is gone at the next closed in between, and that is what its
//! history lists. The same is done here, with the times kept in `settings.program_history` (as
//! UNIX milliseconds) so the list survives a restart.
//!
//! Only closes are recorded, and a close is the program's process exiting: a window going away
//! (a tray program hiding it, a program that keeps running with none) is not history. A program
//! that was already running when Arke started (the resident ones: Explorer itself, a tray tool)
//! is noted by the first scan and never gets an entry, so it is not pushed to the top of the
//! menu for being open; its real exit, when it comes, is recorded like any other. A failed scan
//! records nothing: its empty process list would otherwise read as every program having closed
//! at once. A program with several processes is recorded when its last one exits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::Context;

use super::Workspace;
use crate::settings::SettingsStore;

/// Programs settings keeps: a bound on the history (the menu lists a setting's count of them).
pub(super) const PROGRAM_HISTORY_MAX: usize = 100;

/// One look at the programs running with a window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Scan {
    /// Every live process id from the system's process list: a program followed by the history
    /// is closed once its process id is gone from here, not when its window goes away.
    pub(super) processes: Vec<u32>,
    /// The processes with a visible window right now: the programs the history follows.
    pub(super) windows: Vec<u32>,
    /// The program behind each windowed process id whose image could be read. A process id
    /// missing here is one Windows would not tell us about (an elevated program): it is still
    /// running, so it must not read as closed.
    pub(super) images: Vec<(u32, PathBuf)>,
}

/// What the scans saw, between them.
#[derive(Default)]
pub(super) struct Watched {
    /// The program behind each process id the history follows: windowed at some scan since,
    /// and still running at the last good one.
    seen: HashMap<u32, PathBuf>,
    /// The first good scan only notes what runs: what started before Arke did is not history.
    started: bool,
}

impl Watched {
    /// The programs that closed since the last scan, with `at`.
    ///
    /// A program is closed when its process is gone, or when the system reused its id for
    /// another program: a window that goes away (a tray program hiding, a program closing its
    /// window but staying resident) is not a close. A failed scan (`None`) closes nothing; a
    /// process still running (even one whose image could not be read) closes nothing; and a
    /// program with another process still running closes nothing.
    pub(super) fn observe(&mut self, scan: Option<&Scan>, at: SystemTime) -> Vec<(PathBuf, u64)> {
        let Some(scan) = scan else {
            return Vec::new();
        };
        let live: std::collections::HashSet<u32> = scan.processes.iter().copied().collect();
        let windowed: std::collections::HashSet<u32> = scan.windows.iter().copied().collect();
        let mut next: HashMap<u32, PathBuf> = HashMap::new();
        if self.started {
            // A program followed so far stays followed after its window goes, until it exits.
            for (pid, path) in &self.seen {
                if live.contains(pid) {
                    next.insert(*pid, path.clone());
                }
            }
        }
        for (pid, path) in &scan.images {
            if live.contains(pid) && windowed.contains(pid) {
                next.insert(*pid, path.clone());
            }
        }
        if !self.started {
            self.seen = next;
            self.started = true;
            return Vec::new();
        }
        let mut closed: Vec<PathBuf> = Vec::new();
        for (pid, path) in &self.seen {
            let ended = if live.contains(pid) {
                // The process id may have been reused for another program.
                match scan.images.iter().find(|(image_pid, _)| image_pid == pid) {
                    Some((_, running_now)) => !same(running_now, path),
                    None => false,
                }
            } else {
                true
            };
            if !ended {
                continue;
            }
            // Another process of the same program is still running.
            if next.values().any(|running| same(running, path)) {
                continue;
            }
            if closed.iter().any(|kept| same(kept, path)) {
                continue;
            }
            closed.push(path.clone());
        }
        self.seen = next;
        let at = millis(at);
        closed.into_iter().map(|path| (path, at)).collect()
    }
}

/// Puts `closed` into `entries`, each program once (its newest close wins), newest first,
/// keeping [`PROGRAM_HISTORY_MAX`] of them. Another window may have recorded the same close
/// already: the newer sighting wins, not the last window to write. The settings read uses it
/// too, to keep what this start recorded before the file was read (`settings.rs`).
pub(crate) fn remember(entries: &mut Vec<(PathBuf, u64)>, closed: &[(PathBuf, u64)]) {
    if closed.is_empty() {
        return;
    }
    let mut merged: Vec<(PathBuf, u64)> = closed.to_vec();
    merged.extend(std::mem::take(entries));
    merged.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    for (path, at) in merged {
        if entries.len() >= PROGRAM_HISTORY_MAX {
            break;
        }
        if at == 0 || entries.iter().any(|(kept, _)| same(kept, &path)) {
            continue;
        }
        entries.push((path, at));
    }
}

/// Settings entries in the order the menu wants: newest first, each program once, bounded. A
/// settings file can be old or hand-edited, hence the sort.
pub(super) fn normalized(rows: &[(PathBuf, u64)]) -> Vec<(PathBuf, u64)> {
    let mut rows: Vec<(PathBuf, u64)> = rows.to_vec();
    rows.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    let mut out: Vec<(PathBuf, u64)> = Vec::with_capacity(rows.len().min(PROGRAM_HISTORY_MAX));
    for (path, at) in rows {
        if out.len() >= PROGRAM_HISTORY_MAX {
            break;
        }
        if at == 0 || out.iter().any(|(kept, _)| same(kept, &path)) {
            continue;
        }
        out.push((path, at));
    }
    out
}

/// The entries as the menu takes them: a time each.
pub(super) fn candidates(entries: &[(PathBuf, u64)]) -> Vec<(PathBuf, SystemTime)> {
    entries
        .iter()
        .filter_map(|(path, at)| {
            UNIX_EPOCH
                .checked_add(Duration::from_millis(*at))
                .map(|when| (path.clone(), when))
        })
        .collect()
}

/// `time` as UNIX milliseconds, as settings keeps it.
fn millis(time: SystemTime) -> u64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => u64::try_from(since.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

/// The same program: Windows spells paths regardless of case.
fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// One scan, as the platform hands it over.
#[cfg(windows)]
fn scan_now() -> Option<Scan> {
    let scan = arke_platform::windows::windowed_programs()?;
    Some(Scan {
        processes: scan.processes,
        windows: scan.windows,
        images: scan.images,
    })
}

/// How often the scan looks, as the mod's process scan does.
#[cfg(windows)]
const SCAN_EVERY: Duration = Duration::from_secs(5);

impl Workspace {
    /// The programs that closed, newest first: what the history menu merges with the files
    /// Windows remembers. The scan keeps it current.
    pub(crate) fn program_history_candidates(&self) -> Vec<(PathBuf, SystemTime)> {
        candidates(&self.program_history)
    }

    /// Starts the scan behind the program history: every few seconds the programs running with a
    /// window are read on a thread of their own, and the ones that closed are added to the
    /// history (`settings.program_history`, across restarts). Dropping the window drops the
    /// task and ends the thread.
    pub(super) fn watch_programs(&mut self, cx: &mut Context<Self>) {
        #[cfg(all(not(test), windows))]
        {
            let (tx, rx) = flume::bounded::<Option<Scan>>(1);
            crate::explorer::spawn_thread("program-history", move || loop {
                std::thread::sleep(SCAN_EVERY);
                // The window went: its receiver went with it, so does the thread.
                if tx.send(scan_now()).is_err() {
                    break;
                }
            });
            self._program_scan = Some(cx.spawn(async move |this, cx| {
                while let Ok(scan) = rx.recv_async().await {
                    if this
                        .update(cx, |this, cx| this.record_programs(scan.as_ref(), cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        // Tests drive the scan themselves; a window per test would otherwise scan the machine.
        #[cfg(any(test, not(windows)))]
        let _ = cx;
    }

    /// A scan's closes go into the history and settings; a failed scan records nothing.
    fn record_programs(&mut self, scan: Option<&Scan>, cx: &mut Context<Self>) {
        let closed = self.program_watch.observe(scan, SystemTime::now());
        if closed.is_empty() {
            return;
        }
        let store = SettingsStore::global(cx);
        store.update(cx, |settings, cx| {
            settings.update(|st| remember(&mut st.program_history, &closed), cx);
        });
        // Another window records closes in the same file: read back what settings kept.
        self.program_history = store.read(cx).settings.program_history.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn scan(processes: &[u32], windows: &[u32], images: &[(u32, &str)]) -> Scan {
        Scan {
            processes: processes.to_vec(),
            windows: windows.to_vec(),
            images: images
                .iter()
                .map(|(pid, path)| (*pid, PathBuf::from(path)))
                .collect(),
        }
    }

    fn named(closed: &[(PathBuf, u64)]) -> Vec<String> {
        closed
            .iter()
            .map(|(path, at)| format!("{}@{at}", path.display()))
            .collect()
    }

    #[test]
    fn the_first_scan_only_notes_what_runs() {
        // A program running since before Arke started is not a close, so it has no entry.
        let mut watched = Watched::default();
        let first = scan(
            &[1, 2, 9],
            &[1, 2],
            &[(1, r"C:\resident.exe"), (2, r"C:\opened.exe")],
        );
        assert!(watched.observe(Some(&first), t(1_000)).is_empty());
    }

    #[test]
    fn a_program_that_exited_is_recorded_at_the_scan_that_missed_it() {
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(
                &[1, 2, 9],
                &[1, 2],
                &[(1, r"C:\a.exe"), (2, r"C:\b.exe")],
            )),
            t(1_000),
        );
        let closed = watched.observe(
            Some(&scan(&[1, 9], &[1], &[(1, r"C:\a.exe")])),
            t(2_500),
        );
        assert_eq!(named(&closed), [r"C:\b.exe@2500"]);
    }

    #[test]
    fn a_window_that_went_away_is_not_a_program_that_closed() {
        // A tray program hides its window but keeps running: not history yet.
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(&[1], &[1], &[(1, r"C:\tray.exe")])),
            t(1_000),
        );
        let hidden = watched.observe(Some(&scan(&[1], &[], &[])), t(2_000));
        assert!(hidden.is_empty(), "its process is still running");
        // Its process is gone a scan later: that is the close.
        let closed = watched.observe(Some(&scan(&[], &[], &[])), t(3_000));
        assert_eq!(named(&closed), [r"C:\tray.exe@3000"]);
    }

    #[test]
    fn a_failed_scan_records_nothing_and_forgets_nothing() {
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(
                &[1, 2],
                &[1, 2],
                &[(1, r"C:\a.exe"), (2, r"C:\b.exe")],
            )),
            t(1_000),
        );
        assert!(watched.observe(None, t(2_000)).is_empty());
        // Still both running: the failed scan did not read as b closing.
        assert!(
            watched
                .observe(
                    Some(&scan(
                        &[1, 2],
                        &[1, 2],
                        &[(1, r"C:\a.exe"), (2, r"C:\b.exe")]
                    )),
                    t(3_000)
                )
                .is_empty()
        );
        let closed = watched.observe(Some(&scan(&[1], &[1], &[(1, r"C:\a.exe")])), t(4_000));
        assert_eq!(named(&closed), [r"C:\b.exe@4000"]);
    }

    #[test]
    fn a_program_with_several_processes_closes_when_the_last_one_does() {
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(
                &[1, 2],
                &[1, 2],
                &[(1, r"C:\chrome.exe"), (2, r"C:\chrome.exe")],
            )),
            t(1_000),
        );
        let one_left = watched.observe(
            Some(&scan(&[1, 2], &[1], &[(1, r"C:\chrome.exe")])),
            t(2_000),
        );
        assert!(one_left.is_empty(), "another process of it is running");
        let last_one = watched.observe(Some(&scan(&[3], &[3], &[(3, r"C:\other.exe")])), t(3_000));
        assert_eq!(named(&last_one), [r"C:\chrome.exe@3000"]);
    }

    #[test]
    fn a_program_whose_image_would_not_be_read_is_not_closed() {
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(&[1], &[1], &[(1, r"C:\elevated.exe")])),
            t(1_000),
        );
        // The process runs, but Windows no longer gives its image (it was elevated): still open.
        assert!(
            watched
                .observe(Some(&scan(&[1], &[1], &[])), t(2_000))
                .is_empty()
        );
        let closed = watched.observe(Some(&scan(&[], &[], &[])), t(3_000));
        assert_eq!(named(&closed), [r"C:\elevated.exe@3000"]);
    }

    #[test]
    fn a_reused_process_id_closes_the_program_it_had() {
        let mut watched = Watched::default();
        watched.observe(
            Some(&scan(&[1], &[1], &[(1, r"C:\old.exe")])),
            t(1_000),
        );
        let closed = watched.observe(
            Some(&scan(&[1], &[1], &[(1, r"C:\new.exe")])),
            t(2_000),
        );
        assert_eq!(named(&closed), [r"C:\old.exe@2000"]);
    }

    #[test]
    fn remember_keeps_the_newest_close_of_each_program_first() {
        let mut entries = Vec::new();
        remember(&mut entries, &[(PathBuf::from(r"C:\a.exe"), 10)]);
        remember(&mut entries, &[(PathBuf::from(r"C:\b.exe"), 20)]);
        // The same program spelled with other case is the same program: it moves to the front.
        remember(&mut entries, &[(PathBuf::from(r"c:\A.EXE"), 30)]);
        assert_eq!(
            named(&entries),
            [r"c:\A.EXE@30", r"C:\b.exe@20"],
            "newest first, one entry per program"
        );
    }

    #[test]
    fn an_older_sighting_of_the_same_close_does_not_move_it() {
        // Another window's stale copy reports the close with an earlier time: the newer one
        // settings already keeps wins.
        let mut entries = vec![
            (PathBuf::from(r"C:\a.exe"), 5_000),
            (PathBuf::from(r"C:\b.exe"), 4_000),
        ];
        remember(&mut entries, &[(PathBuf::from(r"C:\a.exe"), 3_000)]);
        assert_eq!(named(&entries), [r"C:\a.exe@5000", r"C:\b.exe@4000"]);
    }

    #[test]
    fn remember_keeps_the_history_bounded() {
        let mut entries = Vec::new();
        for ix in 0..(PROGRAM_HISTORY_MAX as u64 + 30) {
            remember(
                &mut entries,
                &[(PathBuf::from(format!(r"C:\p{ix}.exe")), ix + 1)],
            );
        }
        assert_eq!(entries.len(), PROGRAM_HISTORY_MAX);
        assert_eq!(entries[0].0, PathBuf::from(r"C:\p129.exe"));
        assert_eq!(entries[PROGRAM_HISTORY_MAX - 1].0, PathBuf::from(r"C:\p30.exe"));
    }

    #[test]
    fn saved_entries_are_sorted_and_candidates_keep_their_time() {
        let saved = vec![
            (PathBuf::from(r"C:\old.exe"), 1_000),
            (PathBuf::from(r"C:\new.exe"), 3_000),
            (PathBuf::from(r"c:\OLD.exe"), 2_000),
        ];
        let entries = normalized(&saved);
        assert_eq!(named(&entries), [r"C:\new.exe@3000", r"c:\OLD.exe@2000"]);
        let times = candidates(&entries);
        assert_eq!(times[0].1, t(3_000));
        assert_eq!(times[1].1, t(2_000));
    }
}
