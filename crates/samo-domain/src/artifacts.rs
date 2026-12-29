//! Which folders Samo may suggest clearing: only build output that can be made again (ADR-001 R31).
//!
//! A name alone proves nothing: `src/build` is often code. So a folder that holds a file git keeps is never
//! suggested, a repository Samo can't read gets no suggestions, and the common words need more than their name.
//! The rules are pure; the scanner of each OS hands in the disk through `ProjectDisk`.

use crate::cleanup::validate_trash_target;
use crate::disk::{RawDiskEntry, RawEntryKind};
use crate::git_index::tracked_artifact_dirs;
use crate::paths::is_absolute_path;
use samo_primitives::FileNodeIdentity;
use std::collections::{BTreeMap, BTreeSet};

const ARTIFACT_NAMES: [&str; 15] = [
    "target",
    "node_modules",
    ".venv",
    "venv",
    ".next",
    "dist",
    "build",
    ".cache",
    ".turbo",
    ".parcel-cache",
    "Pods",
    "DerivedData",
    "__pycache__",
    ".pytest_cache",
    ".gradle",
];

/// Files that say what wrote a folder: beside it, or inside it.
const BESIDE_TARGET: [&str; 3] = ["Cargo.toml", "pom.xml", "build.sbt"];
const INSIDE_TARGET: [&str; 2] = ["CACHEDIR.TAG", ".rustc_info.json"];
const INSIDE_VENV: [&str; 1] = ["pyvenv.cfg"];
/// Projects whose tools write `dist` or `build`. Not `Cargo.toml`: Cargo writes `target`, so a `dist` beside it was
/// put there by a person or a script.
const BESIDE_DIST_OR_BUILD: [&str; 7] = [
    "package.json",
    "pyproject.toml",
    "setup.py",
    "build.gradle",
    "build.gradle.kts",
    "CMakeLists.txt",
    "pubspec.yaml",
];

pub fn is_artifact_dir_name(dir_name: &str) -> bool {
    ARTIFACT_NAMES.contains(&dir_name)
}

/// For names git keeps, which may differ in case from the folder on a disk that ignores case.
pub(crate) fn is_artifact_name_in_any_case(dir_name: &str) -> bool {
    ARTIFACT_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(dir_name))
}

fn is_common_word(dir_name: &str) -> bool {
    matches!(dir_name, "dist" | "build")
}

/// What came of reading a file. "Isn't there" and "can't be read" must never be mixed up here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRead {
    Bytes(Vec<u8>),
    Missing,
    Failed,
}

/// The little of the disk these rules need, read by the scanner's crate. Paths are in the shape the scan uses.
pub trait ProjectDisk {
    fn read(&self, path: &str) -> FileRead;
    fn identity(&self, path: &str) -> Option<FileNodeIdentity>;
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// The folder `path` is in: `/a` → `/`, `C:/a` → `C:/`. `None` for a root.
fn parent_of(path: &str) -> Option<&str> {
    if path.ends_with('/') {
        return None;
    }
    let at = path.rfind('/')?;
    let parent = path.get(..at)?;
    if parent.is_empty() || parent.ends_with(':') {
        path.get(..=at)
    } else {
        Some(parent)
    }
}

/// A git repository, as far as clearing folders in it goes.
struct Repo {
    root: String,
    git_dir: String,
    /// The artifact-named folders holding files git keeps, by identity, which holds however the disk spells their
    /// names. `None` when Samo can't tell.
    tracked: Option<BTreeSet<(u64, u64)>>,
}

/// Reads the repository at `root`. `None` when there is none.
fn load_repo(disk: &impl ProjectDisk, root: &str) -> Option<Repo> {
    let dot_git = join(root, ".git");
    disk.identity(&dot_git)?;
    let unreadable = |git_dir: String| {
        Some(Repo {
            root: root.to_string(),
            git_dir,
            tracked: None,
        })
    };
    // In a worktree or a submodule `.git` is a file naming the real folder. Reading a folder as a file fails.
    let (git_dir, is_file) = match disk.read(&dot_git) {
        FileRead::Bytes(bytes) => match named_git_dir(root, &bytes) {
            Some(dir) => (dir, true),
            None => return unreadable(dot_git),
        },
        FileRead::Missing | FileRead::Failed => (dot_git, false),
    };
    let paths = match disk.read(&join(&git_dir, "index")) {
        FileRead::Bytes(index) => tracked_artifact_dirs(&index),
        FileRead::Failed => None,
        FileRead::Missing => match disk.read(&join(&git_dir, "HEAD")) {
            // Git doesn't take a `.git` folder without a HEAD for a repository either.
            FileRead::Missing if !is_file => return None,
            FileRead::Bytes(head) if has_no_commit(disk, &git_dir, &head) => Some(BTreeSet::new()),
            _ => None,
        },
    };
    let Some(paths) = paths else {
        return unreadable(git_dir);
    };
    let tracked = paths
        .iter()
        .filter_map(|dir| disk.identity(&join(root, dir)))
        .map(|id| (id.device_id, id.inode))
        .collect();
    Some(Repo {
        root: root.to_string(),
        git_dir,
        tracked: Some(tracked),
    })
}

fn named_git_dir(root: &str, dot_git: &[u8]) -> Option<String> {
    let named = std::str::from_utf8(dot_git)
        .ok()?
        .strip_prefix("gitdir:")?
        .trim();
    if named.is_empty() {
        None
    } else if is_absolute_path(named) {
        Some(named.to_string())
    } else {
        Some(join(root, named))
    }
}

/// A repository just made has no index because nothing was ever added. One with commits and no index lost it.
fn has_no_commit(disk: &impl ProjectDisk, git_dir: &str, head: &[u8]) -> bool {
    let branch = std::str::from_utf8(head)
        .ok()
        .and_then(|head| head.strip_prefix("ref:"))
        .map(str::trim);
    // `refs/heads/.invalid` is what HEAD says when the branches are kept in another format.
    branch.is_some_and(|branch| {
        !branch.is_empty()
            && !branch.ends_with("/.invalid")
            && disk.read(&join(git_dir, branch)) == FileRead::Missing
            && disk.read(&join(git_dir, "packed-refs")) == FileRead::Missing
    })
}

/// What one ignore file says of the folder at `rel` from it: ignored, kept, or nothing. Only patterns that name the
/// folder itself count, with `*` for one whole folder; anything cleverer says nothing, so it is never a yes.
fn ignore_file_says(content: &str, rel: &str) -> Option<bool> {
    let mut says = None;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (ignored, pattern) = match line.strip_prefix('!') {
            Some(rest) => (false, rest),
            None => (true, line),
        };
        let pattern = pattern
            .strip_suffix("/**")
            .or_else(|| pattern.strip_suffix("/*"))
            .or_else(|| pattern.strip_suffix('/'))
            .unwrap_or(pattern);
        let (any_depth, pattern) = match pattern.strip_prefix("**/") {
            Some(rest) => (true, rest),
            None => (!pattern.contains('/'), pattern),
        };
        let wanted: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
        let mut path: Vec<&str> = rel.split('/').collect();
        if any_depth {
            path.drain(..path.len().saturating_sub(wanted.len()));
        }
        // A bare `*` names every folder, not this one.
        let names_it = wanted.last().is_some_and(|last| *last != "*")
            && wanted.len() == path.len()
            && wanted.iter().zip(&path).all(|(w, p)| *w == "*" || w == p);
        if names_it {
            says = Some(ignored);
        }
    }
    says
}

/// The project told git to leave this folder out, in the repository's ignore files from its root to beside it.
fn is_ignored(disk: &impl ProjectDisk, repo: &Repo, folder: &str) -> bool {
    let mut places: Vec<(&str, String)> =
        std::iter::successors(parent_of(folder), |dir| parent_of(dir))
            .take_while(|dir| dir.len() >= repo.root.len())
            .map(|dir| (dir, join(dir, ".gitignore")))
            .collect();
    places.push((&repo.root, join(&repo.git_dir, "info/exclude")));
    // The nearest file has the last word.
    places
        .iter()
        .find_map(|(dir, file)| {
            let FileRead::Bytes(content) = disk.read(file) else {
                return None;
            };
            let rel = folder
                .strip_prefix(dir.trim_end_matches('/'))?
                .trim_start_matches('/');
            ignore_file_says(&String::from_utf8_lossy(&content), rel)
        })
        .unwrap_or(false)
}

/// The repositories read so far, by their folder.
type Repos<'a> = BTreeMap<&'a str, Option<Repo>>;

/// Whether the repository around `path`, if any, holds nothing of it, and for a common word says to leave it out.
fn git_allows<'a>(
    disk: &impl ProjectDisk,
    repos: &mut Repos<'a>,
    path: &'a str,
    name: &str,
    identity: FileNodeIdentity,
) -> bool {
    let above = || std::iter::successors(parent_of(path), |dir| parent_of(dir));
    for dir in above() {
        repos.entry(dir).or_insert_with(|| load_repo(disk, dir));
    }
    match above().find_map(|dir| repos.get(dir).and_then(Option::as_ref)) {
        None => !is_common_word(name),
        Some(repo) => {
            repo.tracked
                .as_ref()
                .is_some_and(|t| !t.contains(&(identity.device_id, identity.inode)))
                && (!is_common_word(name) || is_ignored(disk, repo, path))
        }
    }
}

/// Which of the folders a scan suggested may still be suggested now, one answer each. A scan is a moment: since
/// then a folder may have gone, another may have its name, or git may have been given a file in it. What needs a
/// walk of the whole folder (a repository deep inside) is as the scan found it.
pub fn still_suggested(disk: &impl ProjectDisk, folders: &[(&str, FileNodeIdentity)]) -> Vec<bool> {
    let mut repos = Repos::new();
    folders
        .iter()
        .map(|&(path, scanned)| {
            let (Some(name), Some(parent)) = (path.rsplit('/').next(), parent_of(path)) else {
                return false;
            };
            let has_any = |dir: &str, names: &[&str]| {
                names.iter().any(|n| disk.identity(&join(dir, n)).is_some())
            };
            let sure = match name {
                "target" => has_any(parent, &BESIDE_TARGET) || has_any(path, &INSIDE_TARGET),
                "venv" => has_any(path, &INSIDE_VENV),
                _ if is_common_word(name) => has_any(parent, &BESIDE_DIST_OR_BUILD),
                _ => is_artifact_dir_name(name),
            };
            sure && validate_trash_target(path, scanned, disk.identity(path)).is_ok()
                && disk.identity(&join(path, ".git")).is_none()
                && git_allows(disk, &mut repos, path, name, scanned)
        })
        .collect()
}

/// The folders to suggest: the outermost ones, inside a project (`in_project`), that pass every rule above.
pub(crate) fn find_artifact_dirs(
    entries: &[RawDiskEntry],
    disk: &impl ProjectDisk,
    in_project: impl Fn(&str) -> bool,
) -> BTreeSet<String> {
    let mut candidates: BTreeMap<&str, (&str, FileNodeIdentity)> = BTreeMap::new();
    let mut signs: BTreeSet<&str> = BTreeSet::new();
    let mut holds_repo: BTreeSet<&str> = BTreeSet::new();
    for entry in entries {
        let name = entry.name.as_str();
        if entry.kind == RawEntryKind::Directory && is_artifact_dir_name(name) {
            candidates.insert(&entry.path, (name, entry.identity));
        } else if name == ".git" {
            holds_repo.extend(std::iter::successors(parent_of(&entry.path), |dir| {
                parent_of(dir)
            }));
        } else if entry.kind == RawEntryKind::File
            && (BESIDE_TARGET.contains(&name)
                || INSIDE_TARGET.contains(&name)
                || INSIDE_VENV.contains(&name)
                || BESIDE_DIST_OR_BUILD.contains(&name))
        {
            signs.insert(&entry.path);
        }
    }
    let has_any =
        |dir: &str, names: &[&str]| names.iter().any(|n| signs.contains(join(dir, n).as_str()));

    let mut repos = Repos::new();
    let mut found: BTreeSet<String> = BTreeSet::new();
    // In path order a folder comes before what is inside it.
    for (path, (name, identity)) in candidates {
        let Some(parent) = parent_of(path) else {
            continue;
        };
        let above = || std::iter::successors(Some(parent), |dir| parent_of(dir));
        if !in_project(path) || above().any(|dir| found.contains(dir)) {
            continue;
        }
        // Without an identity it could never be moved (R2).
        if identity.device_id == 0 && identity.inode == 0 {
            continue;
        }
        let sure = match name {
            "target" => has_any(parent, &BESIDE_TARGET) || has_any(path, &INSIDE_TARGET),
            "venv" => has_any(path, &INSIDE_VENV),
            _ if is_common_word(name) => {
                has_any(parent, &BESIDE_DIST_OR_BUILD) && !holds_repo.contains(path)
            }
            _ => true,
        };
        if !sure || disk.identity(&join(path, ".git")).is_some() {
            continue;
        }

        let safe = git_allows(disk, &mut repos, path, name, identity);
        if safe {
            found.insert(path.to_string());
        }
    }
    found
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::git_index::tests::index;

    /// A disk held in memory: files with their bytes, and folders (`None`).
    #[derive(Default)]
    pub(crate) struct FakeDisk(BTreeMap<String, Option<Vec<u8>>>);

    impl FakeDisk {
        fn folder(mut self, path: &str) -> Self {
            self.0.insert(path.to_string(), None);
            self
        }
        fn file(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
            let mut dir = parent_of(path);
            while let Some(d) = dir {
                self.0.entry(d.to_string()).or_insert(None);
                dir = parent_of(d);
            }
            self.0.insert(path.to_string(), Some(bytes.into()));
            self
        }
        /// A repository at `root` where git keeps `tracked`.
        fn repo(self, root: &str, tracked: &[&str]) -> Self {
            let entries: Vec<(u32, &str)> = tracked.iter().map(|t| (0o100_644, *t)).collect();
            self.file(&join(root, ".git/HEAD"), "ref: refs/heads/main\n")
                .file(&join(root, ".git/index"), index(2, 20, &entries))
        }
        fn entries(&self) -> Vec<RawDiskEntry> {
            self.0
                .iter()
                .map(|(path, bytes)| RawDiskEntry {
                    path: path.clone(),
                    name: path.rsplit('/').next().unwrap_or(path).to_string(),
                    parent_path: parent_of(path).map(str::to_string),
                    kind: if bytes.is_some() {
                        RawEntryKind::File
                    } else {
                        RawEntryKind::Directory
                    },
                    allocated_bytes: 1,
                    identity: self.identity(path).unwrap_or(FileNodeIdentity {
                        device_id: 0,
                        inode: 0,
                    }),
                    project_marker: None,
                })
                .collect()
        }
        fn suggested(&self) -> Vec<String> {
            find_artifact_dirs(&self.entries(), self, |_| true)
                .into_iter()
                .collect()
        }
    }

    impl ProjectDisk for FakeDisk {
        fn read(&self, path: &str) -> FileRead {
            match self.0.get(path) {
                Some(Some(bytes)) if bytes == b"<locked>" => FileRead::Failed,
                Some(Some(bytes)) => FileRead::Bytes(bytes.clone()),
                Some(None) => FileRead::Failed,
                None => FileRead::Missing,
            }
        }
        /// Finds a name in any case, as the Mac's and Windows' disks do.
        fn identity(&self, path: &str) -> Option<FileNodeIdentity> {
            let at = self.0.keys().position(|k| k.eq_ignore_ascii_case(path))?;
            Some(FileNodeIdentity {
                device_id: 1,
                inode: at as u64 + 1,
            })
        }
    }

    #[test]
    fn a_folder_git_keeps_files_in_is_never_suggested() {
        let disk = FakeDisk::default()
            .repo(
                "/p",
                &[
                    "node_modules/own.js",
                    "src/build/a.ts",
                    "src/build/node_modules/k/i.js",
                ],
            )
            .file("/p/package.json", "")
            .file("/p/.gitignore", "build\nnode_modules\n")
            .file("/p/node_modules/own.js", "")
            .file("/p/src/package.json", "")
            .file("/p/src/build/a.ts", "")
            .file("/p/src/build/node_modules/k/i.js", "")
            .file("/p/src/build/x/node_modules/k.js", "")
            .file("/p/web/node_modules/k.js", "");
        // What is inside a folder of code is still looked at.
        assert_eq!(
            disk.suggested(),
            ["/p/src/build/x/node_modules", "/p/web/node_modules"]
        );
    }

    /// What a scan suggested is suggested no more once git, the sign beside it or the folder itself has changed.
    #[test]
    fn a_suggestion_holds_only_while_what_made_it_safe_does() {
        let p = if cfg!(windows) { "C:/w/p" } else { "/w/p" };
        let at = |rest: &str| join(p, rest);
        let disk = |tracked: &[&str], ignore: &str, sign: &str| {
            FakeDisk::default()
                .repo(p, tracked)
                .file(&at(sign), "")
                .file(&at(".gitignore"), ignore)
                .file(&at("package.json"), "")
                .file(&at("dist/a.js"), "")
                .file(&at("node_modules/k.js"), "")
                .file(&at("target/a.o"), "")
        };
        let folders = [at("dist"), at("node_modules"), at("target")];
        let ask = |disk: &FakeDisk| {
            let asked: Vec<_> = folders
                .iter()
                .filter_map(|f| Some((f.as_str(), disk.identity(f)?)))
                .collect();
            still_suggested(disk, &asked)
        };
        let good = disk(&[], "dist\n", "Cargo.toml");
        assert_eq!(good.suggested(), folders);
        assert_eq!(ask(&good), [true, true, true]);
        let kept = disk(&["node_modules/k.js"], "dist\n", "Cargo.toml");
        assert_eq!(ask(&kept), [true, false, true]);
        assert_eq!(ask(&disk(&[], "", "Cargo.toml")), [false, true, true]);
        assert_eq!(ask(&disk(&[], "dist\n", "Cargo.txt")), [true, true, false]);

        let nested = disk(&[], "dist\n", "Cargo.toml").file(&at("node_modules/.git"), "gitdir: x");
        assert_eq!(ask(&nested), [true, false, true]);
        let other = FileNodeIdentity {
            device_id: 1,
            inode: 999,
        };
        let asked = [(folders[2].as_str(), other), ("target", other), (p, other)];
        assert_eq!(still_suggested(&good, &asked), [false, false, false]);
    }

    #[test]
    fn the_disks_spelling_of_a_tracked_folder_does_not_matter() {
        let disk = FakeDisk::default()
            .repo("/p", &["Node_Modules/own.js"])
            .file("/p/node_modules/own.js", "");
        assert!(disk.suggested().is_empty());
    }

    #[test]
    fn dist_and_build_need_a_project_that_writes_and_ignores_them() {
        let project = |root: &str, manifest: &str, ignore: &str| {
            FakeDisk::default()
                .repo(root, &["README.md"])
                .file(&join(root, manifest), "")
                .file(&join(root, ".gitignore"), ignore)
                .file(&join(root, "dist/a.js"), "")
        };
        assert_eq!(
            project("/p", "package.json", "dist/\n").suggested(),
            ["/p/dist"]
        );
        assert_eq!(
            project("C:/p", "package.json", "/dist\r\n").suggested(),
            ["C:/p/dist"]
        );
        // Not ignored: maybe new work not added yet.
        assert!(
            project("/p", "package.json", "node_modules\n")
                .suggested()
                .is_empty()
        );
        // Cargo doesn't write `dist`; a person put it there.
        assert!(
            project("/p", "Cargo.toml", "dist/\n")
                .suggested()
                .is_empty()
        );
        // A clone or a gh-pages worktree inside may hold work of its own.
        assert!(
            project("/p", "package.json", "dist/\n")
                .file("/p/dist/site/.git/HEAD", "ref: refs/heads/x")
                .suggested()
                .is_empty()
        );
        assert!(
            project("/p", "package.json", "dist/\n")
                .file("/p/dist/.git", "gitdir: ../.git/worktrees/dist")
                .suggested()
                .is_empty()
        );
        // No repository, so nothing says it can be made again.
        let loose = FakeDisk::default()
            .file("/p/package.json", "")
            .file("/p/.gitignore", "dist")
            .file("/p/dist/a.js", "")
            .file("/p/node_modules/a.js", "");
        assert_eq!(loose.suggested(), ["/p/node_modules"]);
    }

    #[test]
    fn target_and_venv_need_their_tools_sign() {
        let disk = FakeDisk::default()
            .file("/a/Cargo.toml", "")
            .file("/a/target/x", "")
            .file("/b/target/x", "")
            .file("/c/target/CACHEDIR.TAG", "")
            .file("/d/venv/pyvenv.cfg", "")
            .file("/e/venv/notes.txt", "");
        assert_eq!(disk.suggested(), ["/a/target", "/c/target", "/d/venv"]);
    }

    #[test]
    fn a_file_with_an_artifacts_name_is_not_a_folder() {
        let disk = FakeDisk::default()
            .repo("/p", &[])
            .file("/p/package.json", "")
            .file("/p/.gitignore", "dist\nbuild")
            .file("/p/dist", "")
            .file("/p/node_modules", "");
        assert!(disk.suggested().is_empty());
    }

    #[test]
    fn a_repository_samo_cannot_read_gets_no_suggestions() {
        let with_index = |bytes: &[u8]| {
            FakeDisk::default()
                .file("/p/.git/HEAD", "ref: refs/heads/main\n")
                .file("/p/.git/index", bytes)
                .file("/p/node_modules/a.js", "")
        };
        assert!(with_index(b"<locked>").suggested().is_empty());
        assert!(with_index(b"DIRC").suggested().is_empty());
        // Commits but no index: git keeps files here, and which ones isn't known.
        let lost = FakeDisk::default()
            .file("/p/.git/HEAD", "ref: refs/heads/main\n")
            .file("/p/.git/refs/heads/main", "abc")
            .file("/p/node_modules/a.js", "");
        assert!(lost.suggested().is_empty());
        let other_format = FakeDisk::default()
            .file("/p/.git/HEAD", "ref: refs/heads/.invalid\n")
            .file("/p/.git/reftable/tables.list", "")
            .file("/p/node_modules/a.js", "");
        assert!(other_format.suggested().is_empty());
        let broken_worktree = FakeDisk::default()
            .file("/p/.git", "gitdir: /gone/worktrees/p")
            .file("/p/node_modules/a.js", "");
        assert!(broken_worktree.suggested().is_empty());
    }

    #[test]
    fn a_folder_that_is_itself_a_repository_is_not_suggested() {
        let disk = FakeDisk::default()
            .file("/p/package.json", "")
            .file("/p/node_modules/.git", "gitdir: ../.git/modules/n")
            .file("/p/node_modules/a.js", "");
        assert!(disk.suggested().is_empty());
    }

    #[test]
    fn a_new_repository_and_an_empty_git_folder_hide_nothing() {
        let new = FakeDisk::default()
            .file("/p/.git/HEAD", "ref: refs/heads/main\n")
            .file("/p/node_modules/a.js", "");
        assert_eq!(new.suggested(), ["/p/node_modules"]);
        let stray = FakeDisk::default()
            .repo("/p", &["sub/node_modules/own.js"])
            .folder("/p/sub/.git")
            .file("/p/sub/node_modules/own.js", "");
        assert!(stray.suggested().is_empty(), "the outer repository counts");
    }

    #[test]
    fn a_worktree_reads_the_index_its_git_file_names() {
        for named in ["/main/.git/worktrees/w", "../main/.git/worktrees/w"] {
            let git_dir = join("/w", named);
            let git_dir = if named.starts_with('/') {
                named
            } else {
                &git_dir
            };
            let disk = FakeDisk::default()
                .file("/w/.git", format!("gitdir: {named}\n"))
                .file(
                    &join(git_dir, "index"),
                    index(4, 20, &[(0o100_644, "a/node_modules/x.js")]),
                )
                .file("/w/a/node_modules/x.js", "")
                .file("/w/b/node_modules/x.js", "");
            assert_eq!(disk.suggested(), ["/w/b/node_modules"], "{named}");
        }
    }

    /// Scanning a folder inside a repository must still see the repository above it.
    #[test]
    fn a_repository_above_the_scan_counts() {
        let disk = FakeDisk::default()
            .repo("/r", &["apps/web/node_modules/own.js"])
            .file("/r/apps/web/node_modules/own.js", "");
        let below: Vec<RawDiskEntry> = disk
            .entries()
            .into_iter()
            .filter(|e| e.path.starts_with("/r/apps"))
            .collect();
        assert!(!below.is_empty());
        assert!(find_artifact_dirs(&below, &disk, |_| true).is_empty());
    }

    #[test]
    fn ignore_files_say_yes_only_when_they_name_the_folder() {
        let says = ignore_file_says;
        for yes in [
            "build",
            "build/",
            "/apps/web/build",
            "**/build/",
            "apps/*/build/*",
            "/apps/web/build/**",
        ] {
            assert_eq!(says(yes, "apps/web/build"), Some(true), "{yes}");
        }
        for nothing in [
            "",
            "# build",
            "/build",
            "web/build",
            "*",
            "build/x",
            "builds",
            "*.build",
        ] {
            assert_eq!(says(nothing, "apps/web/build"), None, "{nothing}");
        }
        assert_eq!(
            says("build\n!/apps/web/build", "apps/web/build"),
            Some(false)
        );
        assert_eq!(says("!build\nbuild", "apps/web/build"), Some(true));
    }

    #[test]
    fn a_nearer_ignore_file_has_the_last_word() {
        let disk = FakeDisk::default()
            .repo("/p", &[])
            .file("/p/.gitignore", "build")
            .file("/p/web/.gitignore", "!build")
            .file("/p/web/package.json", "")
            .file("/p/web/build/a.js", "")
            .file("/p/api/package.json", "")
            .file("/p/api/build/a.js", "");
        assert_eq!(disk.suggested(), ["/p/api/build"]);
    }

    #[test]
    fn parents_end_at_each_kind_of_root() {
        assert_eq!(parent_of("/a/b"), Some("/a"));
        assert_eq!(parent_of("/a"), Some("/"));
        assert_eq!(parent_of("/"), None);
        assert_eq!(parent_of("C:/a"), Some("C:/"));
        assert_eq!(parent_of("C:/"), None);
        assert_eq!(parent_of("a"), None);
    }
}
