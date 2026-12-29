//! Agents may read Samo (ADR-007, R33): Claude Code and others ask what Samo suggests clearing and how the computer
//! is doing, instead of scanning the disk themselves. Off until you turn it on in Settings, and there is nothing
//! here that deletes, moves or stops anything.
//!
//! The agent starts Samo's own program as `samo-gpui mcp` and talks to it over its input and output: no window, no
//! socket. That program and the app share one folder, `Agents`: whether access is on, and the last scans.

mod protocol;
mod scans;
mod tools;

pub use scans::AgentFolder;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The one argument that makes Samo's program answer an agent instead of opening its window.
const MODE: &str = "mcp";

/// Answers an agent until it closes the connection, if that is what this program was started for.
pub fn serve_if_asked(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(MODE) {
        return None;
    }
    let Some(folder) = AgentFolder::here() else {
        eprintln!("Samo can't tell where its own folder is.");
        return Some(1);
    };
    protocol::serve(io::stdin().lock(), io::stdout(), &tools::Tools::new(folder));
    Some(0)
}

/// The program an agent starts. On the Mac it is Samo's own. Windows won't replace a program that runs, so there it
/// is a copy, or an open agent would keep Samo from updating.
pub fn program(folder: &AgentFolder, samo: &Path) -> PathBuf {
    if cfg!(windows) {
        folder.path().join("samo-agent.exe")
    } else {
        samo.to_path_buf()
    }
}

/// Makes the copy, or brings it up to `version`. One in use is moved aside, which Windows allows.
pub fn refresh_copy(folder: &AgentFolder, samo: &Path, version: &str) -> io::Result<()> {
    let copy = folder.path().join("samo-agent.exe");
    let says = folder.path().join("samo-agent.version");
    if copy.is_file() && fs::read_to_string(&says).is_ok_and(|v| v == version) {
        return Ok(());
    }
    let new = folder.path().join("samo-agent.new");
    let old = folder.path().join("samo-agent.old");
    fs::copy(samo, &new)?;
    let _ = fs::remove_file(&old);
    let _ = fs::rename(&copy, &old);
    fs::rename(&new, &copy)?;
    let _ = fs::remove_file(&old);
    fs::write(says, version)
}

/// Why agents couldn't find this Samo later: it runs from where macOS or a disk image has put it for now.
pub fn wont_stay(samo: &Path) -> bool {
    let path = samo.to_string_lossy();
    cfg!(target_os = "macos")
        && (path.contains("/AppTranslocation/") || path.starts_with("/Volumes/"))
}

/// `path` as one word of a command line: as it is when plain, else quoted for this OS's shells.
fn quoted(path: &str, windows: bool) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-:".contains(c);
    if path.chars().all(|c| plain(c) || (windows && c == '\\')) {
        path.to_string()
    } else if windows {
        format!("\"{path}\"")
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// What to run once in a terminal so Claude Code knows Samo, in every project.
pub fn claude_command(program: &Path) -> String {
    let program = quoted(&program.to_string_lossy(), cfg!(windows));
    format!("claude mcp add --scope user samo -- {program} {MODE}")
}

/// The same for agents that take JSON.
pub fn json_config(program: &Path) -> String {
    let config = serde_json::json!({
        "mcpServers": { "samo": { "command": program.to_string_lossy(), "args": [MODE] } }
    });
    serde_json::to_string_pretty(&config).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_mcp_argument_starts_the_server() {
        assert_eq!(serve_if_asked(&["samo".into()]), None);
        assert_eq!(serve_if_asked(&["samo".into(), "--mcp".into()]), None);
    }

    #[test]
    fn a_path_is_quoted_only_when_it_must_be() {
        let app = "/Applications/Samo.app/Contents/MacOS/samo-gpui";
        assert_eq!(quoted(app, false), app);
        assert_eq!(quoted("/My Apps/it's", false), r"'/My Apps/it'\''s'");
        assert_eq!(quoted(r"C:\Users\Jo\a.exe", true), r"C:\Users\Jo\a.exe");
        assert_eq!(
            quoted(r"C:\Users\Jo B\a.exe", true),
            r#""C:\Users\Jo B\a.exe""#
        );
    }

    #[test]
    fn the_copy_follows_the_version() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let folder = AgentFolder::at(tmp.path().join("Agents"));
        folder.turn_on()?;
        let samo = tmp.path().join("Samo.exe");
        let copy = folder.path().join("samo-agent.exe");
        fs::write(&samo, "one")?;
        refresh_copy(&folder, &samo, "1")?;
        assert_eq!(fs::read_to_string(&copy)?, "one");
        fs::write(&samo, "two")?;
        refresh_copy(&folder, &samo, "1")?;
        assert_eq!(
            fs::read_to_string(&copy)?,
            "one",
            "same version, left alone"
        );
        refresh_copy(&folder, &samo, "2")?;
        assert_eq!(fs::read_to_string(&copy)?, "two");
        assert!(!folder.path().join("samo-agent.old").exists());
        Ok(())
    }
}
