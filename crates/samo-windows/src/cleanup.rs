//! R2 on Windows (ADR-006 R27): cleanup goes to the Recycle Bin, and Undo brings back the same item. Samo doesn't
//! delete for good: what the Recycle Bin can't take (no bin, bin off, too big, or a volume it can't vouch for) is
//! refused before anything moves.

use crate::identity::{canonical_path, inspect_node_identity};
use crate::scanner::allocated_file_bytes;
use crate::tools::{CREATE_NO_WINDOW, system_tool};
use samo_domain::{normalize_path, validate_trash_target};
use samo_primitives::{ErrorCode, FileNodeIdentity, SamoError, SamoResult};
use std::collections::HashSet;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use sysinfo::Disks;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashOutcome {
    pub original_path: String,
    /// The Recycle Bin item's id, which `restore_from_trash` takes back.
    pub trashed_path: String,
    pub reclaimed_bytes: u64,
}

/// What raising a drive's Recycle Bin to take one item would change. The user sees these figures before anything is
/// written, and `make_room` writes them only after that click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinRaise {
    pub item_bytes: u64,
    /// What the bin already holds on this drive, as far as Samo can tell. `None` when it couldn't list it; the
    /// capacity is then sized as if the bin were full, so nothing already in it is pushed out.
    pub used_bytes: Option<u64>,
    /// The limit Windows shows now, in MB; `None` when this drive has no explicit setting yet.
    pub current_mb: Option<u32>,
    /// The limit to set, in MB: this item, what the bin holds, and a little room; never less than the limit now.
    pub needed_mb: u32,
    /// "Don't move files to the Recycle Bin" is on for this drive (`NukeOnDelete`).
    pub turned_off: bool,
}

/// Whether this drive's Recycle Bin can take `target_path` now, needs its limit raised, or can't take it at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecyclePlan {
    /// It fits beside what the bin already holds, and the bin is on.
    Fits,
    /// Samo can make room by raising (and, if needed, turning on) this drive's bin.
    Raise(BinRaise),
    /// Samo can't offer a safe move, with the reason.
    Refused(String),
}

/// Windows keeps a Recycle Bin on each drive, so there is no one folder to name; this is what it is called. Samo
/// never uses it as a path on Windows.
pub fn default_user_trash_dir() -> SamoResult<PathBuf> {
    Ok(PathBuf::from("Recycle Bin"))
}

/// The bytes `target` takes on disk, each file once.
fn compute_path_allocated_bytes(target: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return 0;
    };
    // A link takes next to nothing; what it points to stays where it is.
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return allocated_file_bytes(target, &meta);
    }
    let mut sum: u64 = 0;
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut stack = vec![target.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let Ok(m) = entry.metadata() else { continue };
            if m.file_type().is_symlink() {
                continue;
            }
            let path = entry.path();
            if m.is_dir() {
                stack.push(path);
            } else if m.is_file()
                && let Some(id) = inspect_node_identity(&path)
                && seen.insert((id.device_id, id.inode))
            {
                sum = sum.saturating_add(allocated_file_bytes(&path, &m));
            }
        }
    }
    sum
}

/// `inside` (in the one shape) is on `mount` or below it, ignoring case as NTFS does.
fn is_on(inside: &str, mount: &str) -> bool {
    let inside = inside.to_ascii_lowercase();
    let mount = mount.to_ascii_lowercase();
    inside == mount || inside.starts_with(&format!("{}/", mount.trim_end_matches('/')))
}

/// What Samo knows about the Recycle Bin of the volume a target is on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BinFacts {
    /// The volume is one `sysinfo` lists.
    listed: bool,
    removable: bool,
    file_system: String,
    /// "Don't move files to the Recycle Bin" for this volume (`NukeOnDelete`).
    nuke_on_delete: Option<u32>,
    /// The most this volume's Recycle Bin holds, in MB (`MaxCapacity`).
    max_capacity_mb: Option<u32>,
    /// The volume's GUID, which its Recycle Bin settings live under; `None` when it isn't mounted at a drive letter.
    guid: Option<String>,
    /// The mount point in the one shape (`C:/`), for telling which bin items are on this volume.
    mount: Option<String>,
    /// The volume's size, which a bin with no explicit setting takes its limit from.
    volume_bytes: u64,
}

/// Why this drive's Recycle Bin can't take anything at all, if it can't. The caller may offer to change the
/// settings only for a drive that passed these checks.
fn refused_reason(facts: &BinFacts) -> Option<String> {
    if !facts.listed {
        return Some(
            "Samo can't see this drive, so it can't be sure of its Recycle Bin".to_string(),
        );
    }
    if facts.removable {
        return Some("this is a removable drive, which has no Recycle Bin".to_string());
    }
    if !facts.file_system.eq_ignore_ascii_case("NTFS") {
        return Some(format!(
            "this drive is {}; Samo cleans only NTFS drives, where it can check a file is the one it measured",
            facts.file_system
        ));
    }
    if facts.guid.is_none() {
        let at_drive_letter = facts
            .mount
            .as_deref()
            .is_some_and(|mount| mount.len() == 3 && mount.ends_with(":/"));
        return Some(if at_drive_letter {
            "Samo can't read this drive's Recycle Bin settings; open the Recycle Bin's Properties once and try again"
                .to_string()
        } else {
            "this drive isn't mounted at a drive letter, so Samo can't read its Recycle Bin settings"
                .to_string()
        });
    }
    None
}

/// R2 on Windows, before anything moves (ADR-006 R27). Windows deletes for good what its Recycle Bin can't take, so
/// Samo cleans only on a fixed NTFS volume it can see (NTFS keeps a file's index stable, which R2's identity check
/// needs), whose Recycle Bin is on and holds at least `bytes` beside the `used_bytes` in it: Windows makes room by
/// deleting the oldest items for good. Anything Samo can't tell is a no, but for a bin it couldn't list, where only
/// the item's own size can be judged.
fn bin_verdict(facts: &BinFacts, bytes: u64, used_bytes: Option<u64>) -> Result<(), String> {
    if let Some(why) = refused_reason(facts) {
        return Err(why);
    }
    match (facts.nuke_on_delete, facts.max_capacity_mb) {
        (Some(0), Some(max_mb)) => {
            let max_bytes = u64::from(max_mb).saturating_mul(1024 * 1024);
            if bytes > max_bytes {
                Err(format!(
                    "it is bigger than this drive's Recycle Bin holds ({max_mb} MB), so Windows would delete it for good"
                ))
            } else if bytes.saturating_add(used_bytes.unwrap_or(0)) > max_bytes {
                Err(format!(
                    "this drive's Recycle Bin is too full to take it ({} of {max_mb} MB used), so Windows would delete older items for good; empty the bin or raise its limit",
                    used_bytes.unwrap_or(0).div_ceil(1024 * 1024)
                ))
            } else {
                Ok(())
            }
        }
        (Some(_), _) => Err("this drive's Recycle Bin is turned off".to_string()),
        _ => Err(
            "Samo can't read this drive's Recycle Bin settings; open the Recycle Bin's Properties once and try again"
                .to_string(),
        ),
    }
}

/// The most a bin may need to hold `item_bytes` plus what is already in it: their sum, rounded up to whole MB, plus
/// 5% (at least 64 MB) so a later, smaller item doesn't push the oldest one out.
fn needed_capacity_mb(item_bytes: u64, used_bytes: u64) -> u32 {
    const MB: u64 = 1024 * 1024;
    let total = item_bytes.saturating_add(used_bytes);
    let mb = total.saturating_add(MB - 1) / MB;
    let headroom = (mb / 20).max(64);
    u32::try_from(mb.saturating_add(headroom).max(1)).unwrap_or(u32::MAX)
}

/// The limit the bin has now, in MB: the one set in its Properties or, when none is, Windows' own: 10% of the
/// volume's first 40 GB and 5% of the rest. Setting less would push what the bin holds out for good.
fn current_limit_mb(facts: &BinFacts) -> u32 {
    const MB: u64 = 1024 * 1024;
    const FIRST: u64 = 40 * 1024 * MB;
    facts.max_capacity_mb.unwrap_or_else(|| {
        let first = facts.volume_bytes.min(FIRST);
        let rest = facts.volume_bytes.saturating_sub(first);
        u32::try_from((first / 10 + rest / 20).div_ceil(MB)).unwrap_or(u32::MAX)
    })
}

/// The plan for a drive Samo can change. `used_bytes` is `None` when the bin couldn't be listed; the capacity is
/// then sized as if it were full, so raising it never pushes an item that is already there out for good.
fn plan_from(facts: &BinFacts, bytes: u64, used_bytes: Option<u64>) -> RecyclePlan {
    if let Some(why) = refused_reason(facts) {
        return RecyclePlan::Refused(why);
    }
    let turned_off = matches!(facts.nuke_on_delete, Some(value) if value != 0);
    if !turned_off
        && let Some(max_mb) = facts.max_capacity_mb
        && let Some(used) = used_bytes
        && bytes.saturating_add(used) <= u64::from(max_mb).saturating_mul(1024 * 1024)
    {
        return RecyclePlan::Fits;
    }
    let limit_mb = current_limit_mb(facts);
    let used = used_bytes.unwrap_or_else(|| u64::from(limit_mb).saturating_mul(1024 * 1024));
    RecyclePlan::Raise(BinRaise {
        item_bytes: bytes,
        used_bytes,
        current_mb: facts.max_capacity_mb,
        needed_mb: needed_capacity_mb(bytes, used).max(limit_mb),
        turned_off,
    })
}

/// The size Windows wrote down for the bin item `$R…` in the `$I…` beside it, a folder's whole contents included.
/// Reading it takes no walk through a deleted `node_modules`. Its layout: a version (1 or 2), then the size, both 64
/// bits, little-endian.
fn recorded_size(info: &[u8]) -> Option<u64> {
    let word = |at: usize| -> Option<u64> {
        Some(u64::from_le_bytes(info.get(at..at + 8)?.try_into().ok()?))
    };
    matches!(word(0)?, 1 | 2).then(|| word(8)).flatten()
}

/// `$I…`, the record of the bin item `$R…`.
fn record_of(item: &Path) -> Option<PathBuf> {
    let name = item.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(item.with_file_name(format!("$I{name}")))
}

/// What a bin item takes: what Windows recorded, or, without a record, what Samo measures.
fn bin_item_bytes(item: &Path) -> u64 {
    record_of(item)
        .and_then(|record| fs::read(record).ok())
        .and_then(|info| recorded_size(&info))
        .unwrap_or_else(|| compute_path_allocated_bytes(item))
}

/// What the Recycle Bin on `mount` already holds, each item once. `None` when Windows wouldn't list it, so the
/// caller can size the bin as if it were full rather than guess low.
fn bin_used_bytes(mount: &str) -> Option<u64> {
    let items = on_own_thread(trash::os_limited::list).ok()?;
    let mut total = 0u64;
    for item in items {
        let id = normalize_path(&item.id.to_string_lossy());
        if !is_on(&id, mount) {
            continue;
        }
        total = total.saturating_add(bin_item_bytes(Path::new(&item.id)));
    }
    Some(total)
}

/// What the bin `facts` describes holds, if Samo can find out.
fn used_bytes_of(facts: &BinFacts) -> Option<u64> {
    facts.mount.as_deref().and_then(bin_used_bytes)
}

/// The volume GUID (`{…}`) of drive `X:`, as Windows' own `mountvol X:\ /L` names it (`\\?\Volume{…}\`). The
/// Recycle Bin's settings are kept under that GUID.
fn volume_guid(drive: &str) -> Option<String> {
    let out = Command::new(system_tool("mountvol.exe"))
        .arg(format!(r"{drive}\"))
        .arg("/L")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let start = text.find("Volume{")? + "Volume".len();
    let end = start + text.get(start..)?.find('}')? + 1;
    text.get(start..end).map(str::to_string)
}

/// `(NukeOnDelete, MaxCapacity in MB)` of the volume's Recycle Bin, as the user set them in its Properties.
fn bin_settings(guid: &str) -> (Option<u32>, Option<u32>) {
    let Ok(key) = windows_registry::CURRENT_USER.open(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
    )) else {
        return (None, None);
    };
    (
        key.get_u32("NukeOnDelete").ok(),
        key.get_u32("MaxCapacity").ok(),
    )
}

/// What Samo can find out about the Recycle Bin of the volume `path` (in the one shape) is on. Only a volume
/// mounted at a drive letter counts, so its settings are the ones read.
fn bin_facts(path: &str) -> BinFacts {
    let disks = Disks::new_with_refreshed_list();
    let volume = disks
        .list()
        .iter()
        .map(|d| (d, normalize_path(&d.mount_point().to_string_lossy())))
        .filter(|(_, mount)| is_on(path, mount))
        .max_by_key(|(_, mount)| mount.len());
    let Some((disk, mount)) = volume else {
        return BinFacts {
            listed: false,
            removable: false,
            file_system: String::new(),
            nuke_on_delete: None,
            max_capacity_mb: None,
            guid: None,
            mount: None,
            volume_bytes: 0,
        };
    };
    let at_drive_letter = mount.len() == 3 && mount.ends_with(":/");
    let guid = match mount.get(..2) {
        Some(drive) if at_drive_letter => volume_guid(drive),
        _ => None,
    };
    let (nuke_on_delete, max_capacity_mb) =
        guid.as_deref().map(bin_settings).unwrap_or((None, None));
    BinFacts {
        listed: true,
        removable: disk.is_removable(),
        file_system: disk.file_system().to_string_lossy().into_owned(),
        nuke_on_delete,
        max_capacity_mb,
        guid,
        mount: Some(mount),
        volume_bytes: disk.total_space(),
    }
}

/// A Recycle Bin call, on a thread of its own: COM starts fresh there whatever the caller's thread uses, and a
/// panic inside the `trash` crate comes back as an error rather than taking Samo down.
fn on_own_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, trash::Error> + Send + 'static,
) -> SamoResult<T> {
    std::thread::Builder::new()
        .name("samo-recycle-bin".to_string())
        .spawn(work)
        .map_err(|e| {
            SamoError::new(
                ErrorCode::InternalError,
                format!("couldn't start the Recycle Bin call: {e}"),
            )
        })?
        .join()
        .map_err(|_| {
            SamoError::new(
                ErrorCode::InternalError,
                "the Recycle Bin call stopped unexpectedly",
            )
        })?
        .map_err(|e| SamoError::new(ErrorCode::InternalError, format!("Recycle Bin: {e}")))
}

/// R2 + RF2 on Windows: checks the target's canonical path against R2 and its `(volume serial, file index)` against
/// the scan, then checks its drive's Recycle Bin can take it, and only then moves it there. Samo doesn't delete for
/// good: what the Recycle Bin can't take is refused before anything moves, and the moved item is found again by its
/// identity, so Undo brings back this item and no other. `_trash_dir` is the Mac's; Windows has a bin per drive.
/// Whether `move_to_trash` would take `target_path` now, checked without moving anything: it is there, R2 allows it
/// (R27), and its drive's Recycle Bin is on and can hold it. Samo asks this before it quits to update itself, so a
/// refusal is said while Samo still runs (R14).
pub fn can_recycle(target_path: &Path) -> Result<(), String> {
    let canonical = canonical_path(target_path)
        .ok_or_else(|| format!("`{}` isn't there", target_path.display()))?;
    let target = PathBuf::from(&canonical);
    let identity =
        inspect_node_identity(&target).ok_or_else(|| format!("`{canonical}` can't be read"))?;
    validate_trash_target(&canonical, identity, Some(identity)).map_err(|e| e.to_string())?;
    let facts = bin_facts(&canonical);
    bin_verdict(
        &facts,
        compute_path_allocated_bytes(&target),
        used_bytes_of(&facts),
    )
}

/// What it would take to move `target_path` to its drive's Recycle Bin, checked before the confirmation dialog so
/// Samo can offer to make room instead of failing after the click (R2, R27). `bytes` is the size the scan measured.
pub fn recycle_plan(
    target_path: &Path,
    scanned_identity: FileNodeIdentity,
    bytes: u64,
) -> RecyclePlan {
    let Some(canonical) = canonical_path(target_path) else {
        return RecyclePlan::Refused(format!("`{}` isn't there", target_path.display()));
    };
    let target = PathBuf::from(&canonical);
    let Some(live_identity) = inspect_node_identity(&target) else {
        return RecyclePlan::Refused(format!("`{canonical}` can't be read"));
    };
    if let Err(e) = validate_trash_target(&canonical, scanned_identity, Some(live_identity)) {
        return RecyclePlan::Refused(e.to_string());
    }
    let facts = bin_facts(&canonical);
    let used_bytes = if refused_reason(&facts).is_some() {
        None
    } else {
        used_bytes_of(&facts)
    };
    plan_from(&facts, bytes, used_bytes)
}

/// Makes room in the drive's Recycle Bin for an item of `needed_mb` (with what it already holds), after the user
/// agreed in the dialog. Turns the bin back on if it was off, and writes the limit Windows' Properties shows, so
/// Undo keeps working and nothing is deleted for good.
pub fn make_room(target_path: &Path, needed_mb: u32) -> SamoResult<()> {
    let Some(canonical) = canonical_path(target_path) else {
        return Err(SamoError::new(
            ErrorCode::NotFound,
            format!("`{}` isn't there", target_path.display()),
        ));
    };
    let facts = bin_facts(&canonical);
    if let Some(why) = refused_reason(&facts) {
        return Err(SamoError::new(ErrorCode::ProtectedPathDenied, why));
    }
    // The limit may have changed since the dialog opened; never lower it.
    let needed_mb = needed_mb.max(current_limit_mb(&facts)).max(1);
    let Some(guid) = facts.guid else {
        return Err(SamoError::new(
            ErrorCode::InternalError,
            "Samo can't read this drive's Recycle Bin settings".to_string(),
        ));
    };
    let key_path =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    let key = windows_registry::CURRENT_USER
        .create(&key_path)
        .map_err(|e| {
            SamoError::new(
                ErrorCode::InternalError,
                format!("Samo couldn't open this drive's Recycle Bin settings: {e}"),
            )
        })?;
    key.set_u32("NukeOnDelete", 0).map_err(|e| {
        SamoError::new(
            ErrorCode::InternalError,
            format!("Samo couldn't turn this drive's Recycle Bin on: {e}"),
        )
    })?;
    key.set_u32("MaxCapacity", needed_mb).map_err(|e| {
        SamoError::new(
            ErrorCode::InternalError,
            format!("Samo couldn't raise this drive's Recycle Bin size: {e}"),
        )
    })?;
    match key.get_u32("MaxCapacity") {
        Ok(read_back) if read_back >= needed_mb => Ok(()),
        Ok(read_back) => Err(SamoError::new(
            ErrorCode::InternalError,
            format!("Windows kept this drive's Recycle Bin at {read_back} MB, not {needed_mb} MB"),
        )),
        Err(e) => Err(SamoError::new(
            ErrorCode::InternalError,
            format!("Samo couldn't read back this drive's Recycle Bin size: {e}"),
        )),
    }
}

pub fn move_to_trash(
    target_path: &Path,
    scanned_identity: FileNodeIdentity,
    _trash_dir: &Path,
) -> SamoResult<TrashOutcome> {
    let Some(canonical) = canonical_path(target_path) else {
        return Err(SamoError::new(
            ErrorCode::NotFound,
            format!(
                "cleanup target `{}` no longer exists",
                target_path.display()
            ),
        ));
    };
    let target = PathBuf::from(&canonical);
    validate_trash_target(&canonical, scanned_identity, inspect_node_identity(&target))?;
    let Some(parent) = target
        .parent()
        .map(|p| normalize_path(&p.to_string_lossy()))
    else {
        return Err(SamoError::new(
            ErrorCode::InvalidInput,
            format!("cannot determine the folder of `{canonical}`"),
        ));
    };

    let reclaimed_bytes = compute_path_allocated_bytes(&target);
    let facts = bin_facts(&canonical);
    bin_verdict(&facts, reclaimed_bytes, used_bytes_of(&facts)).map_err(|why| {
        SamoError::new(
            ErrorCode::ProtectedPathDenied,
            format!("Samo won't move `{canonical}`: {why}. Nothing was changed."),
        )
    })?;

    let started_secs = chrono::Utc::now().timestamp().saturating_sub(2);
    let deleting = target.clone();
    on_own_thread(move || trash::delete(&deleting))?;

    // Found again by identity, not by the name the Recycle Bin shows (which hides known extensions): a recycle on
    // the same drive keeps the file's index, and an older item from the same folder never matches.
    let item = on_own_thread(trash::os_limited::list)?
        .into_iter()
        .filter(|item| {
            item.time_deleted >= started_secs
                && normalize_path(&item.original_parent.to_string_lossy())
                    .eq_ignore_ascii_case(&parent)
        })
        .find(|item| inspect_node_identity(Path::new(&item.id)) == Some(scanned_identity))
        .ok_or_else(|| {
            SamoError::new(
                ErrorCode::InternalError,
                format!(
                    "Samo moved `{canonical}` but can't find it in the Recycle Bin; look for it there by name"
                ),
            )
        })?;

    Ok(TrashOutcome {
        original_path: canonical,
        trashed_path: item.id.to_string_lossy().into_owned(),
        reclaimed_bytes,
    })
}

/// Undo on Windows: puts the Recycle Bin item `trashed_path` back at `original_path`, if that is the folder it came
/// from and nothing at all is there now (not even a link that points nowhere).
pub fn restore_from_trash(trashed_path: &Path, original_path: &Path) -> SamoResult<()> {
    match fs::symlink_metadata(original_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => {
            return Err(SamoError::new(
                ErrorCode::InvalidInput,
                format!(
                    "cannot restore: `{}` already exists",
                    original_path.display()
                ),
            ));
        }
    }
    let (Some(wanted_parent), Some(name)) = (
        original_path.parent().and_then(canonical_folder),
        original_path.file_name(),
    ) else {
        return Err(SamoError::new(
            ErrorCode::InvalidInput,
            format!(
                "cannot restore to `{}`: its folder is gone",
                original_path.display()
            ),
        ));
    };
    let id = trashed_path.as_os_str().to_os_string();
    let mut item = on_own_thread(trash::os_limited::list)?
        .into_iter()
        .find(|item| item.id == id)
        .ok_or_else(|| {
            SamoError::new(
                ErrorCode::NotFound,
                format!(
                    "`{}` is no longer in the Recycle Bin",
                    trashed_path.display()
                ),
            )
        })?;
    let came_from = normalize_path(&item.original_parent.to_string_lossy());
    if !came_from.eq_ignore_ascii_case(&wanted_parent) {
        return Err(SamoError::new(
            ErrorCode::InvalidInput,
            format!(
                "the Recycle Bin item came from `{came_from}`, not `{}`",
                original_path.display()
            ),
        ));
    }
    // The Recycle Bin shows names without known extensions; the item goes back under its real name.
    item.name = name.to_os_string();
    on_own_thread(move || trash::os_limited::restore_all([item]))
}

/// A folder's canonical path in the one shape, if it is there.
fn canonical_folder(folder: &Path) -> Option<String> {
    fs::canonicalize(folder)
        .ok()
        .map(|p| normalize_path(&p.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn what_samo_wont_recycle_is_known_before_anything_moves() {
        // Windows' own folder (R27), and a path that isn't there, are refused without touching the Recycle Bin.
        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert!(can_recycle(Path::new(&windows)).is_err());
        assert!(can_recycle(Path::new(r"C:\no\such\folder\for\samo")).is_err());
    }

    /// Hygiene for tests on the real Recycle Bin: puts back anything that came from under `dir`, so a failed lookup
    /// can never leave a test's files in KJ's bin.
    fn put_back_strays(dir: &Path) {
        let Some(dir) = canonical_path(dir).map(|d| d.to_ascii_lowercase()) else {
            return;
        };
        if let Ok(items) = trash::os_limited::list() {
            let strays: Vec<_> = items
                .into_iter()
                .filter(|i| {
                    is_on(
                        &normalize_path(&i.original_parent.to_string_lossy()).to_ascii_lowercase(),
                        &dir,
                    )
                })
                .collect();
            let _ = trash::os_limited::restore_all(strays);
        }
    }

    /// A file whose extension Windows hides (`.mp4`) is found again by its identity, not by its shown name.
    #[test]
    fn recycles_and_restores_a_single_file_with_its_extension() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let file = tmp.path().join("movie.mp4");
        fs::write(&file, vec![7u8; 8192]).map_err(|e| e.to_string())?;
        let id = inspect_node_identity(&file).ok_or("no identity")?;

        let outcome = move_to_trash(&file, id, Path::new("unused"));
        let gone = !file.exists();
        let restored = outcome
            .as_ref()
            .map(|o| restore_from_trash(Path::new(&o.trashed_path), &file));
        put_back_strays(tmp.path());

        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(gone);
        assert!(matches!(restored, Ok(Ok(()))), "{restored:?}");
        assert_eq!(inspect_node_identity(&file), Some(id));
        Ok(())
    }

    /// R2 on Windows decides before anything moves: only a fixed NTFS volume Samo can see, whose Recycle Bin is on
    /// and can hold the item (ADR-006 R27). Anything Samo can't tell is a no.
    #[test]
    fn the_bin_rules_refuse_before_anything_moves() {
        let ok = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: Some(0),
            max_capacity_mb: Some(7047),
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: 0,
        };
        let gb = 1024 * 1024 * 1024;
        assert!(bin_verdict(&ok, gb, Some(0)).is_ok());
        assert!(bin_verdict(&ok, gb, Some(5 * gb)).is_ok());
        assert!(
            bin_verdict(&ok, gb, Some(6 * gb)).is_err(),
            "older items would go for good"
        );
        assert!(bin_verdict(&ok, gb, None).is_ok(), "couldn't be listed");
        assert!(
            bin_verdict(&ok, 8 * gb, None).is_err(),
            "too big for the bin"
        );
        let refused = [
            BinFacts {
                nuke_on_delete: Some(1),
                ..ok.clone()
            },
            BinFacts {
                nuke_on_delete: None,
                ..ok.clone()
            },
            BinFacts {
                max_capacity_mb: None,
                ..ok.clone()
            },
            BinFacts {
                removable: true,
                ..ok.clone()
            },
            BinFacts {
                listed: false,
                ..ok.clone()
            },
            BinFacts {
                file_system: "FAT32".to_string(),
                ..ok.clone()
            },
            BinFacts {
                file_system: "ReFS".to_string(),
                ..ok.clone()
            },
        ];
        for facts in refused {
            assert!(bin_verdict(&facts, 1024, Some(0)).is_err(), "{facts:?}");
        }
    }

    /// A too-big item is offered a bin size that holds it and what is already there, so raising it never pushes an
    /// older item out for good.
    #[test]
    fn a_full_bin_is_sized_for_what_it_already_holds() -> Result<(), String> {
        let gb = 1024 * 1024 * 1024;
        let ok = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: Some(0),
            max_capacity_mb: Some(21_029),
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: 0,
        };
        assert_eq!(plan_from(&ok, 4 * gb, Some(0)), RecyclePlan::Fits);
        assert_eq!(plan_from(&ok, 4 * gb, Some(16 * gb)), RecyclePlan::Fits);
        // It is under the limit on its own, but not beside what the bin holds.
        let RecyclePlan::Raise(raise) = plan_from(&ok, 4 * gb, Some(20 * gb)) else {
            return Err("expected a raise".to_string());
        };
        assert_eq!(raise.used_bytes, Some(20 * gb));
        assert_eq!(raise.needed_mb, 24 * 1024 + 1_228);
        let plan = plan_from(&ok, 26 * gb, Some(10 * gb));
        let RecyclePlan::Raise(raise) = plan else {
            return Err(format!("expected a raise, got {plan:?}"));
        };
        assert_eq!(raise.current_mb, Some(21_029));
        assert_eq!(raise.item_bytes, 26 * gb);
        assert_eq!(raise.used_bytes, Some(10 * gb));
        assert!(raise.needed_mb >= 36 * 1024, "{}", raise.needed_mb);
        assert!(!raise.turned_off);
        Ok(())
    }

    /// When the bin can't be listed, its capacity is sized as if it were full: never low enough to push an item
    /// that is already there out for good.
    #[test]
    fn an_unreadable_bin_is_sized_as_if_it_were_full() -> Result<(), String> {
        let gb = 1024 * 1024 * 1024;
        let ok = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: Some(0),
            max_capacity_mb: Some(21_029),
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: 0,
        };
        let plan = plan_from(&ok, 26 * gb, None);
        let RecyclePlan::Raise(raise) = plan else {
            return Err(format!("expected a raise, got {plan:?}"));
        };
        assert_eq!(raise.used_bytes, None);
        assert!(raise.needed_mb >= 47 * 1024, "{}", raise.needed_mb);
        Ok(())
    }

    /// A bin with no explicit limit and a listing that failed is still sized for what Windows' default (5% of the
    /// volume) could hold, so raising it never pushes an older item out for good.
    #[test]
    fn an_unreadable_unset_bin_keeps_the_windows_default() -> Result<(), String> {
        let tb = 1024u64 * 1024 * 1024 * 1024;
        let unset = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: None,
            max_capacity_mb: None,
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: tb,
        };
        let plan = plan_from(&unset, 1024 * 1024, None);
        let RecyclePlan::Raise(raise) = plan else {
            return Err(format!("expected a raise, got {plan:?}"));
        };
        assert!(raise.needed_mb >= 51 * 1024, "{}", raise.needed_mb);
        Ok(())
    }

    /// A bin that is off, or has no explicit setting yet, is offered back on with room for the item.
    #[test]
    fn a_bin_that_is_off_or_unset_is_offered_back_on() -> Result<(), String> {
        let ok = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: Some(0),
            max_capacity_mb: Some(21_029),
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: 0,
        };
        let off = BinFacts {
            nuke_on_delete: Some(1),
            ..ok.clone()
        };
        let plan = plan_from(&off, 1024, Some(0));
        let RecyclePlan::Raise(raise) = plan else {
            return Err(format!("expected a raise, got {plan:?}"));
        };
        assert!(raise.turned_off);
        assert_eq!(raise.needed_mb, 21_029, "turning it on never shrinks it");

        let unset = BinFacts {
            nuke_on_delete: None,
            max_capacity_mb: None,
            volume_bytes: 1024 * 1024 * 1024 * 1024,
            ..ok.clone()
        };
        let plan = plan_from(&unset, 1024, Some(0));
        let RecyclePlan::Raise(raise) = plan else {
            return Err(format!("expected a raise, got {plan:?}"));
        };
        assert_eq!(raise.current_mb, None);
        assert!(!raise.turned_off);
        // Windows' own limit for 1 TB: 10% of 40 GB and 5% of the other 984 GB.
        assert_eq!(raise.needed_mb, 4_096 + 50_381);

        // A bigger item still raises it past the limit.
        let RecyclePlan::Raise(raise) = plan_from(&off, 30 * 1024 * 1024 * 1024, Some(0)) else {
            return Err("expected a raise".to_string());
        };
        assert_eq!(raise.needed_mb, 30 * 1024 + 1_536);
        Ok(())
    }

    /// What can't be made safe (a removable or unseen drive, another file system, no readable settings) is refused
    /// even when the item is small.
    #[test]
    fn a_bin_samo_cannot_change_is_refused() {
        let ok = BinFacts {
            listed: true,
            removable: false,
            file_system: "NTFS".to_string(),
            nuke_on_delete: Some(0),
            max_capacity_mb: Some(21_029),
            guid: Some("{00000000-0000-0000-0000-000000000000}".to_string()),
            mount: Some("C:/".to_string()),
            volume_bytes: 0,
        };
        let refused = [
            BinFacts {
                removable: true,
                ..ok.clone()
            },
            BinFacts {
                listed: false,
                ..ok.clone()
            },
            BinFacts {
                file_system: "FAT32".to_string(),
                ..ok.clone()
            },
            BinFacts {
                guid: None,
                ..ok.clone()
            },
        ];
        for facts in refused {
            assert!(
                matches!(plan_from(&facts, 1024, Some(0)), RecyclePlan::Refused(_)),
                "{facts:?}"
            );
        }
    }

    /// The capacity keeps 5% (at least 64 MB) of room, so a later smaller item doesn't push the oldest one out.
    #[test]
    fn capacity_has_headroom() {
        assert_eq!(needed_capacity_mb(0, 0), 64);
        assert_eq!(needed_capacity_mb(1, 0), 65);
        assert_eq!(needed_capacity_mb(2048 * 1024 * 1024, 0), 2150);
    }

    #[test]
    fn a_bin_items_size_is_read_from_its_record() {
        let record = |version: u64, size: u64| {
            let mut bytes = version.to_le_bytes().to_vec();
            bytes.extend(size.to_le_bytes());
            bytes.extend([0u8; 12]);
            bytes
        };
        assert_eq!(
            recorded_size(&record(2, 5_000_000_000)),
            Some(5_000_000_000)
        );
        assert_eq!(recorded_size(&record(1, 7)), Some(7));
        assert_eq!(recorded_size(&record(3, 7)), None);
        assert_eq!(recorded_size(&[2, 0, 0]), None);
        assert_eq!(
            record_of(Path::new(r"C:\$Recycle.Bin\S-1-5\$RAB12CD.mp4")),
            Some(PathBuf::from(r"C:\$Recycle.Bin\S-1-5\$IAB12CD.mp4"))
        );
        assert_eq!(record_of(Path::new(r"C:\x\movie.mp4")), None);
    }

    /// Undo never lands on something at the original path, not even a link that points nowhere.
    #[test]
    fn restore_never_lands_on_a_link() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let link = tmp.path().join("target");
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(tmp.path().join("nowhere"))
            .output()
            .map(|o| o.status.success())
            .map_err(|e| e.to_string())?;
        assert!(made, "mklink /J needs no admin rights");
        assert_eq!(
            restore_from_trash(Path::new(r"C:\no-such-bin-item"), &link).map_err(|e| e.code),
            Err(ErrorCode::InvalidInput)
        );
        Ok(())
    }

    /// The real Recycle Bin: the test always restores what it moved, before asserting anything else.
    #[test]
    fn recycles_and_restores_the_same_item() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        // As the temp folder reports itself, which may hold an 8.3 short name (`KONGPH~1`).
        let target = tmp.path().join("proj").join("target");
        fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        fs::write(target.join("a.rlib"), vec![1u8; 4096]).map_err(|e| e.to_string())?;
        let id = inspect_node_identity(&target).ok_or("no identity")?;

        let moved = move_to_trash(&target, id, Path::new("unused"));
        let gone = !target.exists();
        // What Windows itself wrote about the folder now in its bin.
        let recorded = moved.as_ref().ok().and_then(|o| {
            let record = record_of(Path::new(&o.trashed_path))?;
            recorded_size(&fs::read(record).ok()?)
        });
        let restored = moved
            .as_ref()
            .map(|o| restore_from_trash(Path::new(&o.trashed_path), &target))
            .map_err(|e| e.code);
        put_back_strays(tmp.path());
        let outcome = moved.map_err(|e| e.message)?;

        assert!(matches!(restored, Ok(Ok(()))), "{restored:?}");
        assert!(gone, "the target should have left its folder");
        assert_eq!(recorded, Some(4096), "a folder's record counts its files");
        assert!(!outcome.trashed_path.is_empty());
        assert!(outcome.reclaimed_bytes > 0);
        assert!(
            !outcome.original_path.contains('~'),
            "{}",
            outcome.original_path
        );
        assert_eq!(inspect_node_identity(&target), Some(id));
        assert_eq!(
            restore_from_trash(Path::new(&outcome.trashed_path), &target).map_err(|e| e.code),
            Err(ErrorCode::InvalidInput)
        );
        Ok(())
    }

    #[test]
    fn a_replaced_target_is_refused_and_untouched() -> Result<(), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let target = tmp.path().join("proj").join("target");
        fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        let scanned = inspect_node_identity(&target).ok_or("no identity")?;
        // Replaced under the same name since the scan.
        fs::remove_dir(&target).map_err(|e| e.to_string())?;
        fs::create_dir(&target).map_err(|e| e.to_string())?;
        fs::write(target.join("new.rlib"), b"keep me").map_err(|e| e.to_string())?;

        assert_eq!(
            move_to_trash(&target, scanned, Path::new("unused")).map_err(|e| e.code),
            Err(ErrorCode::InodeIdentityMismatch)
        );
        assert!(target.join("new.rlib").exists());
        assert_eq!(
            move_to_trash(Path::new(r"C:\Windows"), scanned, Path::new("unused"))
                .map_err(|e| e.code),
            Err(ErrorCode::ProtectedPathDenied)
        );
        Ok(())
    }
}
