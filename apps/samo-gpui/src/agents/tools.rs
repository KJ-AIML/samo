//! What an agent can ask. Every tool reads; none deletes, moves or stops anything (R33). What a scan suggested is
//! looked at again on the disk before it is told, and what can't be read is said, never made up (R3).

use super::scans::{AgentFolder, covers, measured_at};
use crate::hub::{Heat, read_thermal};
use crate::places::{home_dir, scan_root};
use crate::platform::{LiveDisk, SystemCollector, scan_directory, volume_space};
use crate::theme::format_bytes;
use crate::words::{COMPUTER, TRASH};
use samo_blueprint::{DEFAULT_SAMPLE_INTERVAL_MS, ScanConfig};
use samo_domain::{group_processes_on, sort_groups, still_suggested};
use samo_primitives::{ProjectArtifactItem, ProjectSummary, Reading, ScanSnapshot};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long CPU, disk and network are watched for one answer: they are rates, so one look says nothing.
const WATCH: Duration = Duration::from_secs(1);

type Answer = Result<Value, String>;

pub struct Tools {
    folder: AgentFolder,
    /// One measurement at a time.
    measuring: Mutex<()>,
}

fn text_arg<'a>(args: &'a Value, name: &str) -> Result<Option<&'a str>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be text.")),
    }
}

fn count_arg(args: &Value, name: &str) -> Result<Option<u64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("`{name}` must be a whole number, 0 or more.")),
    }
}

fn limit_arg(args: &Value, default: u64, most: u64) -> Result<usize, String> {
    let limit = count_arg(args, "limit")?.unwrap_or(default).clamp(1, most);
    Ok(usize::try_from(limit).unwrap_or(usize::MAX))
}

/// The folder asked about, in the shape scans use: `~` opened, no slash at the end.
fn folder_arg(args: &Value) -> Result<Option<String>, String> {
    let Some(asked) = text_arg(args, "folder")? else {
        return Ok(None);
    };
    let path = match asked.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            format!("{}{rest}", home_dir())
        }
        _ => asked.to_string(),
    };
    if !samo_domain::is_absolute_path(&path.replace('\\', "/")) {
        return Err(format!("`folder` must be a full path; \"{asked}\" isn't."));
    }
    let shape = scan_root(&path);
    let trimmed = shape.trim_end_matches('/');
    Ok(Some(if trimmed.is_empty() || trimmed.ends_with(':') {
        format!("{trimmed}/")
    } else {
        trimmed.to_string()
    }))
}

fn when(at_ms: i64) -> Value {
    let now = chrono::Utc::now().timestamp_millis();
    let at = chrono::DateTime::from_timestamp_millis(at_ms)
        .map(|t| t.with_timezone(&chrono::Local).to_rfc3339());
    json!({ "at": at, "minutes_ago": (now - at_ms).max(0) / 60_000 })
}

fn size(bytes: u64) -> Value {
    json!({ "bytes": bytes, "text": format_bytes(bytes) })
}

/// A reading's value, or why there is none.
fn known<T: Serialize>(reading: &Reading<T>) -> Value {
    match reading {
        Reading::Available { value, .. } => json!(value),
        Reading::Unsupported { reason } => json!({ "unavailable": reason }),
        Reading::Stopped { .. } => json!({ "unavailable": "stopped" }),
    }
}

/// A reading with its value rounded, for figures no one needs to eight places.
fn whole<T>(reading: &Reading<T>, round: impl Fn(&T) -> T) -> Reading<T> {
    match reading {
        Reading::Available {
            value,
            sampled_at_ms,
        } => Reading::available(round(value), *sampled_at_ms),
        Reading::Unsupported { reason } => Reading::unsupported(*reason),
        Reading::Stopped { since_ms } => Reading::stopped(*since_ms),
    }
}

fn rounded(cores: &[f32]) -> Vec<f32> {
    cores.iter().map(|v| v.round()).collect()
}

/// How full the disk holding `path` is now.
fn disk_now(path: &str) -> Value {
    let (name, total, used, free) = volume_space(path);
    if total == 0 {
        return json!({ "unavailable": "not_reported" });
    }
    json!({ "name": name, "total": size(total), "used": size(used), "free": size(free) })
}

struct Suggestion<'a> {
    item: &'a ProjectArtifactItem,
    project: &'a ProjectSummary,
}

/// What the scans suggest, the largest first, each folder once. `scans` come newest first: where two cover the same
/// place, the newer one is right, also about what is no longer there.
fn suggested<'a>(scans: &'a [ScanSnapshot], within: Option<&str>) -> Vec<Suggestion<'a>> {
    let mut by_path: BTreeMap<&str, Suggestion> = BTreeMap::new();
    for (i, scan) in scans.iter().enumerate() {
        let newer = scans.get(..i).unwrap_or_default();
        for project in &scan.projects {
            for item in &project.artifacts {
                let told = newer.iter().any(|n| covers(&n.root_path, &item.path));
                if !told && within.is_none_or(|w| covers(w, &item.path)) {
                    by_path.insert(&item.path, Suggestion { item, project });
                }
            }
        }
    }
    let paths: HashSet<&str> = by_path.keys().copied().collect();
    let inside_another = |path: &str| {
        path.rmatch_indices('/')
            .filter_map(|(at, _)| path.get(..at))
            .any(|above| paths.contains(above))
    };
    let mut all: Vec<Suggestion> = by_path
        .into_values()
        .filter(|s| !inside_another(&s.item.path))
        .collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.item.bytes));
    all
}

fn how_to_clear() -> String {
    let by_command = if Path::new("/usr/bin/trash").exists() {
        " (`/usr/bin/trash <path>`)"
    } else {
        ""
    };
    format!(
        "Samo doesn't clear anything for an agent. Show the person the list and get a yes for the folders in it. \
         Then they can clear them in Samo's Projects page, or you move each folder to the {TRASH}{by_command}, \
         never `rm`. Leave out a project that is building or running now. The space comes back only when the \
         {TRASH} is emptied, which is the person's to do."
    )
}

impl Tools {
    pub fn new(folder: AgentFolder) -> Self {
        Self {
            folder,
            measuring: Mutex::new(()),
        }
    }

    /// The tools as an agent sees them, always in this order.
    pub fn list() -> Vec<Value> {
        let folder = |about: &str| json!({ "type": "string", "description": about });
        let limit = |most: u64, default: u64| json!({ "type": "integer", "minimum": 1, "maximum": most, "default": default });
        let tool = |name: &str, title: &str, about: &str, properties: Value, required: &[&str]| {
            json!({
                "name": name,
                "title": title,
                "description": about,
                "inputSchema": {
                    "type": "object", "properties": properties, "required": required,
                    "additionalProperties": false,
                },
                "annotations": {
                    "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true,
                    "openWorldHint": false,
                },
            })
        };
        vec![
            tool(
                "what_to_clear",
                "What can be cleared",
                "Build output that can be made again (target, node_modules, .venv, an ignored dist and so on), the \
                 largest first, from Samo's last scans. Answers at once, no scan needed. Folders holding files git \
                 keeps are never listed, and each one is checked on the disk again before it is told. Sizes are \
                 from the scan; `measured` says how old it is. Samo doesn't delete: see `how_to_clear`.",
                json!({
                    "folder": folder("Only inside this folder (full path). Default: everything measured."),
                    "min_mb": { "type": "integer", "minimum": 0, "description": "Leave out smaller ones." },
                    "limit": limit(500, 25),
                }),
                &[],
            ),
            tool(
                "disk_usage",
                "Where the space went",
                "How full the disk is now, and from Samo's last scan of a folder: kinds of file, the largest \
                 folders, files and projects.",
                json!({
                    "folder": folder("A folder Samo has measured, or one inside it. Default: the last measured."),
                    "limit": limit(50, 15),
                }),
                &[],
            ),
            tool(
                "system_status",
                "How the computer is doing",
                "CPU, memory and its pressure, swap, disk and network activity, free disk space, uptime, and on a \
                 Mac its heat. Takes about a second. What the system doesn't report says `unavailable`.",
                json!({}),
                &[],
            ),
            tool(
                "top_processes",
                "What is using the computer",
                "The apps using the most CPU, memory or disk, each with its helper processes added up. CPU is in \
                 percent of one core, so it can pass 100. Takes about a second.",
                json!({
                    "sort": { "type": "string", "enum": ["cpu", "memory", "disk"], "default": "cpu" },
                    "limit": limit(50, 10),
                }),
                &[],
            ),
            tool(
                "measure_again",
                "Measure a folder again",
                "Scans a folder Samo has already measured, when the last scan is too old or much has changed \
                 since. Can take from seconds to minutes; the other tools answer at once from the last scan.",
                json!({ "folder": folder("A folder Samo has measured, or one inside it (full path).") }),
                &["folder"],
            ),
        ]
    }

    /// Runs a tool. `None` when there is no such tool.
    pub fn call(&self, name: &str, args: &Value) -> Option<Answer> {
        let run = match name {
            "what_to_clear" => Self::what_to_clear,
            "disk_usage" => Self::disk_usage,
            "system_status" => |_: &Self, _: &Value| Ok(system_status()),
            "top_processes" => |_: &Self, args: &Value| top_processes(args),
            "measure_again" => Self::measure_again,
            _ => return None,
        };
        // Asked each time, so turning access off holds at once, for agents already connected too.
        if !self.folder.is_on() {
            return Some(Err(
                "Agent access is off in Samo. The person can turn it on in Samo → Settings → Agents.".into(),
            ));
        }
        Some(run(self, args))
    }

    /// The scans kept, newest first, and the newest one covering `folder`.
    fn scans_for(&self, folder: Option<&str>) -> Result<(Vec<ScanSnapshot>, usize), String> {
        let scans = self.folder.scans();
        if scans.is_empty() {
            return Err(
                "Samo has no scan to read yet. The person can open Samo and let it measure a folder.".into(),
            );
        }
        let at = match folder {
            None => 0,
            Some(f) => scans
                .iter()
                .position(|s| covers(&s.root_path, f))
                .ok_or_else(|| {
                    let roots: Vec<&str> = scans.iter().map(|s| s.root_path.as_str()).collect();
                    format!(
                        "Samo hasn't measured {f}. Measured: {}. The person can pick another folder in Samo.",
                        roots.join(", ")
                    )
                })?,
        };
        Ok((scans, at))
    }

    fn what_to_clear(&self, args: &Value) -> Answer {
        let folder = folder_arg(args)?;
        let min_bytes = count_arg(args, "min_mb")?
            .unwrap_or(0)
            .saturating_mul(1 << 20);
        let limit = limit_arg(args, 25, 500)?;
        // A folder that holds measured ones is a fair question too, so only one that touches none is refused.
        let scans = match &folder {
            Some(f) if self.folder.scans().iter().any(|s| covers(f, &s.root_path)) => {
                self.folder.scans()
            }
            _ => self.scans_for(folder.as_deref())?.0,
        };
        let all = suggested(&scans, folder.as_deref());
        let asked: Vec<_> = all
            .iter()
            .map(|s| (s.item.path.as_str(), s.item.identity))
            .collect();
        let still = still_suggested(&LiveDisk, &asked);
        let left_out = still.iter().filter(|ok| !**ok).count();
        let kept: Vec<&Suggestion> = all
            .iter()
            .zip(still)
            .filter(|(s, ok)| *ok && s.item.bytes >= min_bytes)
            .map(|(s, _)| s)
            .collect();
        let total: u64 = kept.iter().map(|s| s.item.bytes).sum();
        let folders: Vec<Value> = kept
            .iter()
            .take(limit)
            .map(|s| {
                json!({
                    "path": s.item.path,
                    "bytes": s.item.bytes,
                    "size": format_bytes(s.item.bytes),
                    "project": s.project.name,
                    "project_kind": s.project.kind,
                })
            })
            .collect();
        let measured: Vec<Value> = scans
            .iter()
            .filter(|s| {
                folder
                    .as_deref()
                    .is_none_or(|f| covers(&s.root_path, f) || covers(f, &s.root_path))
            })
            .map(|s| json!({ "folder": s.root_path, "when": when(measured_at(s)) }))
            .collect();
        Ok(json!({
            "total": size(total),
            "count": kept.len(),
            "not_listed": kept.len() - folders.len(),
            "folders": folders,
            "left_out": { "count": left_out, "why": "gone, changed or no longer safe since the scan" },
            "measured": measured,
            "how_to_clear": how_to_clear(),
        }))
    }

    fn disk_usage(&self, args: &Value) -> Answer {
        let folder = folder_arg(args)?;
        let limit = limit_arg(args, 15, 50)?;
        let (scans, at) = self.scans_for(folder.as_deref())?;
        let scan = scans.get(at).ok_or("Samo has no scan to read yet.")?;
        let root = folder.as_deref().unwrap_or(&scan.root_path);
        let whole = root == scan.root_path;
        let folders: Vec<Value> = scan
            .largest_folders
            .iter()
            .filter(|f| f.path != root && covers(root, &f.path))
            .take(limit)
            .map(|f| json!({ "path": f.path, "size": format_bytes(f.bytes), "files": f.file_count, "kind": f.category }))
            .collect();
        let files: Vec<Value> = scan
            .largest_files
            .iter()
            .filter(|f| covers(root, &f.path))
            .take(limit)
            .map(|f| json!({ "path": f.path, "size": format_bytes(f.bytes), "kind": f.category }))
            .collect();
        let mut projects: Vec<&ProjectSummary> = scan
            .projects
            .iter()
            .filter(|p| covers(root, &p.root_path))
            .collect();
        projects.sort_by_key(|p| std::cmp::Reverse(p.total_bytes));
        let projects: Vec<Value> = projects
            .into_iter()
            .take(limit)
            .map(|p| {
                json!({
                    "path": p.root_path, "kind": p.kind, "size": format_bytes(p.total_bytes),
                    "build_output": format_bytes(p.artifact_bytes),
                })
            })
            .collect();
        let mut result = json!({
            "disk_now": disk_now(root),
            "folder": root,
            "measured": when(measured_at(scan)),
            "largest_folders": folders,
            "largest_files": files,
            "projects": projects,
            "measured_folders": scans.iter().map(|s| &s.root_path).collect::<Vec<_>>(),
        });
        if whole {
            result["size"] = size(scan.scanned_bytes);
            result["files"] = json!(scan.scanned_files);
            result["could_not_read"] = json!(scan.unreadable_paths);
            result["kinds"] = scan
                .categories
                .iter()
                .filter(|c| c.bytes > 0)
                .map(
                    |c| json!({ "kind": c.category, "size": format_bytes(c.bytes), "files": c.file_count }),
                )
                .collect();
        } else {
            result["note"] = json!(format!(
                "From the scan of {}, which keeps only its largest folders and files, so smaller ones here \
                 are missing.",
                scan.root_path
            ));
        }
        Ok(result)
    }

    fn measure_again(&self, args: &Value) -> Answer {
        let folder =
            folder_arg(args)?.ok_or("`folder` is needed: the full path of a measured folder.")?;
        let (scans, at) = self.scans_for(Some(&folder))?;
        let root = scans
            .get(at)
            .ok_or("Samo has no scan to read yet.")?
            .root_path
            .clone();
        let Ok(_one) = self.measuring.try_lock() else {
            return Err("Samo is already measuring for you. Wait for that answer.".into());
        };
        let started = Instant::now();
        let scan = scan_directory("scn_agent".into(), Path::new(&root), ScanConfig::default())
            .map_err(|e| e.message)?;
        self.folder
            .keep(&scan)
            .map_err(|e| format!("Samo measured {root} but couldn't keep the scan: {e}."))?;
        let one = std::slice::from_ref(&scan);
        let can_clear = suggested(one, None);
        Ok(json!({
            "folder": root,
            "measured": when(measured_at(&scan)),
            "took_seconds": started.elapsed().as_secs(),
            "size": size(scan.scanned_bytes),
            "files": scan.scanned_files,
            "could_not_read": scan.unreadable_paths,
            "can_clear": {
                "count": can_clear.len(),
                "size": size(can_clear.iter().map(|s| s.item.bytes).sum()),
            },
            "disk_now": disk_now(&root),
        }))
    }
}

/// A collector that has watched for `WATCH`.
fn watched() -> SystemCollector {
    let mut collector = SystemCollector::new(DEFAULT_SAMPLE_INTERVAL_MS);
    std::thread::sleep(WATCH);
    collector.sample_tick();
    collector
}

fn system_status() -> Value {
    let snap = watched().snapshot(true, "", "cpu");
    let (system, now) = (&snap.system, &snap.latest);
    let memory = match now.memory.as_value() {
        Some(m) => json!({
            "total": size(m.total_bytes),
            "used": size(m.used_bytes),
            "available": size(m.available_bytes),
            "pressure": m.pressure,
            "swap_used": size(m.swap_used_bytes),
            "compressed_bytes": known(&m.compressed_bytes),
        }),
        None => known(&now.memory),
    };
    let disk = match now.disk_io.as_value() {
        Some(d) => json!({
            "read_per_second": size(d.read_bytes_per_sec),
            "write_per_second": size(d.write_bytes_per_sec),
        }),
        None => known(&now.disk_io),
    };
    let network = match now.network.as_value() {
        Some(n) => json!({
            "in_per_second": size(n.rx_bytes_per_sec),
            "out_per_second": size(n.tx_bytes_per_sec),
        }),
        None => known(&now.network),
    };
    let heat = match read_thermal() {
        Some(t) => json!({
            "state": match t.heat {
                Heat::Nominal => "normal",
                Heat::Fair => "fair",
                Heat::Serious => "serious",
                Heat::Critical => "critical",
            },
            "low_power_mode": t.low_power,
        }),
        None => json!({ "unavailable": "platform_not_supported" }),
    };
    json!({
        "computer": {
            "kind": COMPUTER,
            "system": system.os_version,
            "chip": system.chip_brand,
            "cores": system.physical_cores,
            "logical_cores": system.logical_cores,
            "up_hours": system.uptime_secs / 3600,
        },
        "cpu": {
            "percent": known(&whole(&now.cpu_overall_pct, |v| v.round())),
            "performance_cores_percent": known(&whole(&now.cpu_perf_cores_pct, |c| rounded(c))),
            "efficiency_cores_percent": known(&whole(&now.cpu_eff_cores_pct, |c| rounded(c))),
        },
        "memory": memory,
        "disk_now": disk_now(&home_dir()),
        "disk_activity": disk,
        "network": network,
        "heat": heat,
        "processes": snap.total_processes,
    })
}

fn top_processes(args: &Value) -> Answer {
    let sort = text_arg(args, "sort")?.unwrap_or("cpu");
    if !["cpu", "memory", "disk"].contains(&sort) {
        return Err(format!("`sort` is cpu, memory or disk, not \"{sort}\"."));
    }
    let limit = limit_arg(args, 10, 50)?;
    let rows = watched().snapshot(false, "", sort).processes;
    let mut groups = group_processes_on(&rows, &HashSet::new(), cfg!(windows));
    sort_groups(&mut groups, &rows, sort);
    let apps: Vec<Value> = groups
        .iter()
        .take(limit)
        .map(|g| {
            let pids: Vec<u32> = g
                .members
                .iter()
                .filter_map(|&i| rows.get(i))
                .map(|r| r.identity.pid)
                .collect();
            json!({
                "name": g.name,
                "path": g.bundle.as_deref().or_else(|| {
                    let first = rows.get(*g.members.first()?)?;
                    Some(first.executable_path.as_str())
                }),
                "cpu_percent_of_one_core": (f64::from(g.cpu_pct) * 10.0).round() / 10.0,
                "memory": format_bytes(g.memory_bytes),
                "disk_per_second": format_bytes(g.disk_bytes_per_sec),
                "processes": pids.len(),
                "pids": pids.iter().take(10).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({ "sorted_by": sort, "apps": apps, "all_processes": rows.len() }))
}

#[cfg(test)]
mod tests {
    use super::super::scans::tests::scan;
    use super::*;
    use samo_primitives::FileNodeIdentity;
    use std::fs;

    fn project(root: &str, artifacts: &[(&str, u64)]) -> ProjectSummary {
        let identity = FileNodeIdentity {
            device_id: 1,
            inode: 1,
        };
        ProjectSummary {
            name: "p".into(),
            root_path: root.into(),
            kind: "Rust".into(),
            total_bytes: 9,
            artifact_bytes: 9,
            source_bytes: 0,
            artifacts: artifacts
                .iter()
                .map(|(path, bytes)| ProjectArtifactItem {
                    name: "target".into(),
                    path: (*path).into(),
                    bytes: *bytes,
                    identity,
                })
                .collect(),
            identity,
        }
    }

    #[test]
    fn the_newer_scan_has_the_last_word() {
        let mut newer = scan("/d/a", 2);
        newer.projects = vec![project("/d/a", &[("/d/a/target", 5)])];
        let mut older = scan("/d", 1);
        older.projects = vec![
            project("/d/a", &[("/d/a/target", 70), ("/d/a/x/target", 60)]),
            project("/d/b", &[("/d/b/target", 8), ("/d/b/target/in/target", 4)]),
        ];
        let scans = [newer, older];
        let told = |within: Option<&str>| -> Vec<(String, u64)> {
            suggested(&scans, within)
                .iter()
                .map(|s| (s.item.path.clone(), s.item.bytes))
                .collect()
        };
        assert_eq!(
            told(None),
            [
                ("/d/b/target".to_string(), 8),
                ("/d/a/target".to_string(), 5)
            ]
        );
        assert_eq!(told(Some("/d/a")), [("/d/a/target".to_string(), 5)]);
    }

    /// A real folder, measured for real: a Rust project with a `target`, and one whose git keeps its own.
    fn measured() -> Result<(tempfile::TempDir, Tools, String), String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        // As given: on the Mac the real path is under /private, where Samo suggests nothing (R2).
        let root = tmp.path();
        let work = root.join("work");
        let app = work.join("app");
        fs::create_dir_all(app.join("target")).map_err(|e| e.to_string())?;
        fs::write(app.join("Cargo.toml"), "").map_err(|e| e.to_string())?;
        fs::write(app.join("target/a.o"), vec![1; 300_000]).map_err(|e| e.to_string())?;
        let folder = AgentFolder::at(root.join("Agents"));
        folder.turn_on().map_err(|e| e.to_string())?;
        let place = scan_root(&work.to_string_lossy());
        let first = scan_directory("t".into(), Path::new(&place), ScanConfig::default())
            .map_err(|e| e.message)?;
        folder.keep(&first).map_err(|e| e.to_string())?;
        Ok((tmp, Tools::new(folder), place))
    }

    fn ask(tools: &Tools, name: &str, args: Value) -> Answer {
        tools.call(name, &args).ok_or("no such tool")?
    }

    #[test]
    fn what_can_be_cleared_is_looked_at_again_before_it_is_told() -> Result<(), String> {
        let (_tmp, tools, place) = measured()?;
        let target = format!("{place}/app/target");
        let got = ask(&tools, "what_to_clear", json!({}))?;
        assert_eq!(got["folders"][0]["path"], json!(target));
        assert!(got["total"]["bytes"].as_u64() >= Some(300_000));
        assert_eq!(got["left_out"]["count"], 0);
        // Asked for bigger ones only, or in another place.
        let got = ask(&tools, "what_to_clear", json!({ "min_mb": 1 }))?;
        assert_eq!(got["count"], 0);
        assert!(
            ask(
                &tools,
                "what_to_clear",
                json!({ "folder": format!("{place}-2") })
            )
            .is_err()
        );

        // The same name, but another folder than the one measured.
        fs::rename(&target, format!("{place}/app/old")).map_err(|e| e.to_string())?;
        fs::create_dir(&target).map_err(|e| e.to_string())?;
        fs::write(format!("{target}/b.o"), [1; 9]).map_err(|e| e.to_string())?;
        let got = ask(&tools, "what_to_clear", json!({}))?;
        assert_eq!(
            (&got["count"], &got["left_out"]["count"]),
            (&json!(0), &json!(1))
        );

        // Measured again, it is told again, as it is now.
        let again = ask(
            &tools,
            "measure_again",
            json!({ "folder": format!("{place}/app/") }),
        )?;
        assert_eq!(again["folder"], json!(place));
        let got = ask(&tools, "what_to_clear", json!({ "folder": place }))?;
        assert_eq!(got["folders"][0]["path"], json!(target));
        assert!(got["total"]["bytes"].as_u64() < Some(300_000));
        Ok(())
    }

    #[test]
    fn a_folder_nobody_measured_is_refused() -> Result<(), String> {
        let (tmp, tools, place) = measured()?;
        let outside = tmp.path().to_string_lossy().to_string();
        for (tool, folder) in [
            ("measure_again", outside.as_str()),
            ("disk_usage", outside.as_str()),
            ("measure_again", "work"),
        ] {
            assert!(
                ask(&tools, tool, json!({ "folder": folder })).is_err(),
                "{tool}"
            );
        }
        assert!(ask(&tools, "measure_again", json!({})).is_err());
        assert!(ask(&tools, "disk_usage", json!({ "limit": -1 })).is_err());
        let got = ask(&tools, "disk_usage", json!({}))?;
        assert_eq!((&got["folder"], &got["files"]), (&json!(place), &json!(2)));
        tools.folder.turn_off().map_err(|e| e.to_string())?;
        assert!(ask(&tools, "disk_usage", json!({})).is_err());
        Ok(())
    }

    #[test]
    fn the_computers_state_says_what_is_missing() -> Result<(), String> {
        let status = system_status();
        assert!(status["memory"]["total"]["bytes"].as_u64() > Some(0));
        if cfg!(windows) {
            assert_eq!(status["heat"]["unavailable"], "platform_not_supported");
        }
        let top = top_processes(&json!({ "sort": "memory", "limit": 3 }))?;
        assert_eq!(top["apps"].as_array().map(Vec::len), Some(3));
        assert!(top_processes(&json!({ "sort": "name" })).is_err());
        let gone: Reading<u32> = Reading::stopped(5);
        assert_eq!(known(&gone), json!({ "unavailable": "stopped" }));
        Ok(())
    }
}
