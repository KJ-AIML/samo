//! Reads git's index (`.git/index`), the list of the files git keeps, without running `git`: on a Mac with no
//! developer tools, running it opens Apple's install dialog. Format: git's `gitformat-index`, versions 2 to 4.

use crate::artifacts::is_artifact_name_in_any_case;
use std::collections::BTreeSet;

const GITLINK: u32 = 0o160_000;
const TYPE_MASK: u32 = 0o170_000;

/// The folders with an artifact's name (`build`, `dist`, …) that hold a file git keeps, as paths from the
/// repository's root. `None` when the index can't be read in full, which must never be taken for "none".
pub fn tracked_artifact_dirs(index: &[u8]) -> Option<BTreeSet<String>> {
    // The object names are SHA-1 or, in newer repositories, SHA-256; the index doesn't say which.
    parse(index, 20).or_else(|| parse(index, 32))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let four = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(four.try_into().ok()?))
}

fn be16(bytes: &[u8], at: usize) -> Option<u16> {
    let two = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(two.try_into().ok()?))
}

/// Git's variable-length number, as version 4 writes how much of the previous name to drop.
fn varint(bytes: &[u8], at: &mut usize) -> Option<usize> {
    let mut byte = *bytes.get(*at)?;
    *at = at.checked_add(1)?;
    let mut value = usize::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = *bytes.get(*at)?;
        *at = at.checked_add(1)?;
        value = value
            .checked_add(1)?
            .checked_mul(128)?
            .checked_add(usize::from(byte & 0x7f))?;
    }
    Some(value)
}

fn parse(index: &[u8], hash_len: usize) -> Option<BTreeSet<String>> {
    if index.get(..4)? != b"DIRC" {
        return None;
    }
    let version = be32(index, 4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let count = be32(index, 8)?;
    let mut at = 12usize;
    let mut name: Vec<u8> = Vec::new();
    let mut found = BTreeSet::new();
    for _ in 0..count {
        let start = at;
        let mode = be32(index, start.checked_add(24)?)?;
        let flags_at = start.checked_add(40)?.checked_add(hash_len)?;
        let flags = be16(index, flags_at)?;
        at = flags_at.checked_add(2)?;
        if flags & 0x4000 != 0 {
            if version < 3 {
                return None;
            }
            at = at.checked_add(2)?;
        }
        if version == 4 {
            let dropped = varint(index, &mut at)?;
            name.truncate(name.len().checked_sub(dropped)?);
        } else {
            name.clear();
        }
        let rest = index.get(at..)?;
        let len = rest.iter().position(|b| *b == 0)?;
        name.extend_from_slice(rest.get(..len)?);
        at = at.checked_add(len)?;
        if version == 4 {
            at = at.checked_add(1)?;
        } else {
            // One to eight zero bytes, to a multiple of eight.
            let size = at.checked_sub(start)?;
            at = at.checked_add(8 - size % 8)?;
        }
        if name.is_empty() {
            return None;
        }
        note_artifact_dirs(&name, mode & TYPE_MASK == GITLINK, &mut found)?;
    }
    // What follows must be whole extensions and then the checksum, or the entries weren't read right.
    let end = index.len().checked_sub(hash_len)?;
    while at < end {
        let signature = index.get(at..at.checked_add(4)?)?;
        // A small letter marks an extension that must be understood. `sdir` (folders left out of a sparse
        // checkout) changes nothing here; `link` keeps the names in another file.
        if signature.first()?.is_ascii_lowercase() && signature != b"sdir" {
            return None;
        }
        let size = usize::try_from(be32(index, at.checked_add(4)?)?).ok()?;
        at = at.checked_add(8)?.checked_add(size)?;
    }
    (at == end).then_some(found)
}

/// Adds each folder of `name` that has an artifact's name. A submodule (`is_dir`) is itself a folder.
fn note_artifact_dirs(name: &[u8], is_dir: bool, found: &mut BTreeSet<String>) -> Option<()> {
    let mut from = 0usize;
    let ends = name
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'/')
        .map(|(at, _)| at)
        .chain(is_dir.then_some(name.len()));
    for end in ends {
        let is_artifact =
            std::str::from_utf8(name.get(from..end)?).is_ok_and(is_artifact_name_in_any_case);
        if is_artifact {
            let dir = std::str::from_utf8(name.get(..end)?).ok()?;
            if !found.contains(dir) {
                found.insert(dir.to_string());
            }
        }
        from = end.checked_add(1)?;
    }
    Some(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const FILE: u32 = 0o100_644;

    /// An index as git writes it, holding `entries` (mode, name), which must be in order.
    pub(crate) fn index(version: u32, hash_len: usize, entries: &[(u32, &str)]) -> Vec<u8> {
        let mut out = b"DIRC".to_vec();
        out.extend(version.to_be_bytes());
        out.extend((entries.len() as u32).to_be_bytes());
        let mut previous = "";
        for (mode, name) in entries {
            let start = out.len();
            out.extend([1u8; 24]);
            out.extend(mode.to_be_bytes());
            out.extend([1u8; 12]);
            out.extend(vec![7u8; hash_len]);
            let extended = version == 3;
            let flags = (name.len().min(0xfff) as u16) | if extended { 0x4000 } else { 0 };
            out.extend(flags.to_be_bytes());
            if extended {
                out.extend([0x20, 0]);
            }
            if version == 4 {
                let shared = previous
                    .bytes()
                    .zip(name.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                let dropped = previous.len() - shared;
                if dropped >= 128 {
                    out.push(0x80 | (((dropped - 128) >> 7) as u8));
                }
                out.push((dropped & 0x7f) as u8);
                out.extend(name.as_bytes().iter().skip(shared));
                out.push(0);
                previous = name;
            } else {
                out.extend(name.as_bytes());
                let size = out.len() - start;
                out.extend(vec![0u8; 8 - size % 8]);
            }
        }
        out.extend(b"TREE");
        out.extend(3u32.to_be_bytes());
        out.extend([9u8; 3]);
        out.extend(vec![5u8; hash_len]);
        out
    }

    fn dirs(index: &[u8]) -> Option<Vec<String>> {
        tracked_artifact_dirs(index).map(|d| d.into_iter().collect())
    }

    #[test]
    fn every_version_and_hash_gives_the_same_folders() {
        let long = format!("src/{}/build/a.rs", "x".repeat(300));
        let entries = [
            (FILE, "Cargo.toml"),
            (FILE, "app/build/deep/node_modules/x.js"),
            (FILE, "app/build/mod.rs"),
            (FILE, "dist"),
            (GITLINK, "site/dist"),
            (FILE, long.as_str()),
            (FILE, "z"),
        ];
        let expected = Some(vec![
            "app/build".to_string(),
            "app/build/deep/node_modules".to_string(),
            "site/dist".to_string(),
            format!("src/{}/build", "x".repeat(300)),
        ]);
        for version in [2, 3, 4] {
            for hash_len in [20, 32] {
                assert_eq!(
                    dirs(&index(version, hash_len, &entries)),
                    expected,
                    "version {version}, hash {hash_len}"
                );
            }
        }
    }

    #[test]
    fn a_name_in_another_case_still_counts() {
        assert_eq!(
            dirs(&index(2, 20, &[(FILE, "Build/a.rs")])),
            Some(vec!["Build".to_string()])
        );
    }

    /// Whatever can't be read in full is "don't know", at every length it could be cut.
    #[test]
    fn a_damaged_or_split_index_is_never_read_as_empty() {
        let whole = index(2, 20, &[(FILE, "a"), (FILE, "build/b.rs")]);
        assert!(dirs(&whole).is_some());
        for len in 0..whole.len() {
            // Cut between the entries and the checksum, every entry was still read.
            let read = dirs(whole.get(..len).unwrap_or_default());
            assert!(read.is_none() || read == dirs(&whole), "{len}: {read:?}");
        }
        let mut split = index(2, 20, &[]);
        for (at, byte) in b"link".iter().enumerate() {
            if let Some(slot) = split.get_mut(12 + at) {
                *slot = *byte;
            }
        }
        assert_eq!(dirs(&split), None);
        assert_eq!(dirs(&index(5, 20, &[(FILE, "a")])), None);
        assert_eq!(dirs(b""), None);
    }

    #[test]
    fn an_empty_index_tracks_nothing() {
        assert_eq!(dirs(&index(2, 20, &[])), Some(Vec::new()));
    }
}
