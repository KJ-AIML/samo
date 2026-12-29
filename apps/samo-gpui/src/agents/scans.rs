//! The folder the app and the agent's Samo share: whether access is on, and the last scans, one file per measured
//! folder. The app writes a scan here only while access is on, and turning it off deletes them.

use samo_primitives::ScanSnapshot;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Raised when a scan's file changes shape; files of another shape are not read.
const FORMAT: u32 = 1;
/// Measured folders kept, the newest.
const KEPT: usize = 5;

#[derive(Serialize, Deserialize)]
struct ScanFile {
    format: u32,
    scan: ScanSnapshot,
}

#[derive(Debug, Clone)]
pub struct AgentFolder(PathBuf);

/// When a scan was finished, or if it doesn't say, started.
pub fn measured_at(scan: &ScanSnapshot) -> i64 {
    scan.completed_at_ms.unwrap_or(scan.started_at_ms)
}

/// Is `path` the folder `root`, or in it?
pub fn covers(root: &str, path: &str) -> bool {
    let root = root.trim_end_matches('/');
    path.strip_prefix(root)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl AgentFolder {
    /// In Samo's own folder: the Mac's Application Support, Windows' `%LOCALAPPDATA%`.
    pub fn here() -> Option<Self> {
        let samo = if cfg!(windows) {
            crate::instance::dir()?
        } else {
            let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
            PathBuf::from(home).join("Library/Application Support/Samo")
        };
        Some(Self::at(samo.join("Agents")))
    }

    pub fn at(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    fn access(&self) -> PathBuf {
        self.0.join("access.txt")
    }

    fn scans_dir(&self) -> PathBuf {
        self.0.join("scans")
    }

    /// Whether agents may read Samo. Anything but a clear yes is a no.
    pub fn is_on(&self) -> bool {
        fs::read_to_string(self.access()).is_ok_and(|text| text.trim() == "on")
    }

    pub fn turn_on(&self) -> io::Result<()> {
        make_private_dir(&self.0)?;
        make_private_dir(&self.scans_dir())?;
        self.write(&self.access(), b"on\n")
    }

    /// Agents are refused from here on, and the scans kept for them are deleted.
    pub fn turn_off(&self) -> io::Result<()> {
        let gone = |result: io::Result<()>| match result {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        gone(fs::remove_file(self.access()))?;
        for (file, _) in self.files() {
            gone(fs::remove_file(file))?;
        }
        Ok(())
    }

    /// Keeps `scan` for agents, if access is on.
    pub fn keep(&self, scan: &ScanSnapshot) -> io::Result<()> {
        if !self.is_on() {
            return Ok(());
        }
        let mut scan = scan.clone();
        // Where the map draws its circles means nothing to an agent.
        scan.balls.clear();
        let mut hasher = DefaultHasher::new();
        scan.root_path.hash(&mut hasher);
        let file = self
            .scans_dir()
            .join(format!("{:016x}.json", hasher.finish()));
        let bytes = serde_json::to_vec(&ScanFile {
            format: FORMAT,
            scan,
        })?;
        self.write(&file, &bytes)?;
        for (old, _) in self.read_files().into_iter().skip(KEPT) {
            let _ = fs::remove_file(old);
        }
        // Turned off while this was being written.
        if !self.is_on() {
            let _ = fs::remove_file(&file);
        }
        Ok(())
    }

    /// The scans kept, the newest first.
    pub fn scans(&self) -> Vec<ScanSnapshot> {
        self.read_files()
            .into_iter()
            .take(KEPT)
            .map(|(_, scan)| scan)
            .collect()
    }

    fn read_files(&self) -> Vec<(PathBuf, ScanSnapshot)> {
        let mut scans: Vec<(PathBuf, ScanSnapshot)> = self
            .files()
            .into_iter()
            .filter(|(path, _)| path.extension().is_some_and(|e| e == "json"))
            .filter_map(|(path, _)| {
                let file: ScanFile = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
                (file.format == FORMAT).then_some((path, file.scan))
            })
            .collect();
        scans.sort_by_key(|(_, scan)| std::cmp::Reverse(measured_at(scan)));
        let mut seen = HashSet::new();
        scans.retain(|(_, scan)| seen.insert(scan.root_path.clone()));
        scans
    }

    fn files(&self) -> Vec<(PathBuf, fs::FileType)> {
        let Ok(dir) = fs::read_dir(self.scans_dir()) else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|entry| Some((entry.path(), entry.file_type().ok()?)))
            .filter(|(_, kind)| kind.is_file())
            .collect()
    }

    /// Written beside the file and moved into place. The app and an agent's Samo may write at once, so each has its
    /// own name for the file on the way.
    fn write(&self, file: &Path, bytes: &[u8]) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = file.with_extension(format!("{}-{n}.tmp", std::process::id()));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, file).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }
}

/// Only you can open it: the scans name your files.
fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use samo_primitives::ScanProgressStatus;

    pub(crate) fn scan(root: &str, at_ms: i64) -> ScanSnapshot {
        ScanSnapshot {
            scan_id: "t".into(),
            root_path: root.into(),
            volume_name: "Disk".into(),
            status: ScanProgressStatus::Completed,
            started_at_ms: at_ms,
            completed_at_ms: Some(at_ms),
            volume_total_bytes: 100,
            volume_used_bytes: 60,
            volume_free_bytes: 40,
            scanned_bytes: 10,
            scanned_files: 1,
            unreadable_paths: 0,
            categories: Vec::new(),
            largest_folders: Vec::new(),
            largest_files: Vec::new(),
            projects: Vec::new(),
            balls: Vec::new(),
        }
    }

    #[test]
    fn nothing_is_kept_until_it_is_turned_on() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = AgentFolder::at(tmp.path().join("Samo/Agents"));
        assert!(!folder.is_on());
        folder.keep(&scan("/a", 1))?;
        assert!(!folder.path().exists());

        folder.turn_on()?;
        folder.keep(&scan("/a", 1))?;
        assert!(folder.is_on());
        assert_eq!(folder.scans().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [folder.path().to_path_buf(), folder.scans_dir()] {
                assert_eq!(fs::metadata(dir)?.permissions().mode() & 0o777, 0o700);
            }
        }

        folder.turn_off()?;
        assert!(!folder.is_on());
        assert!(folder.files().is_empty(), "the scans are gone");
        folder.turn_off()
    }

    #[test]
    fn one_scan_a_folder_and_only_the_newest_folders() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = AgentFolder::at(tmp.path().join("Agents"));
        folder.turn_on()?;
        for at in 1..=7 {
            folder.keep(&scan(&format!("/{at}"), at))?;
        }
        folder.keep(&scan("/6", 9))?;
        let kept: Vec<(String, i64)> = folder
            .scans()
            .iter()
            .map(|s| (s.root_path.clone(), measured_at(s)))
            .collect();
        let want = [("/6", 9), ("/7", 7), ("/5", 5), ("/4", 4), ("/3", 3)];
        assert_eq!(kept, want.map(|(root, at)| (root.to_string(), at)));
        assert_eq!(folder.files().len(), KEPT);
        Ok(())
    }

    #[test]
    fn a_damaged_or_foreign_file_is_passed_over() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = AgentFolder::at(tmp.path().join("Agents"));
        folder.turn_on()?;
        folder.keep(&scan("/a", 1))?;
        fs::write(folder.scans_dir().join("half.json"), "{\"format\":1,")?;
        fs::write(
            folder.scans_dir().join("new.json"),
            "{\"format\":2,\"scan\":{}}",
        )?;
        assert_eq!(folder.scans().len(), 1);
        fs::write(folder.access(), "maybe")?;
        assert!(!folder.is_on());
        Ok(())
    }

    #[test]
    fn a_folder_covers_itself_and_what_is_in_it() {
        assert!(covers("/a", "/a") && covers("/a", "/a/b") && covers("/", "/a"));
        assert!(covers("C:/", "C:/a"));
        assert!(!covers("/a", "/ab") && !covers("/a/b", "/a"));
    }
}
