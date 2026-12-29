//! Samo's program as an agent starts it (ADR-007): `samo-gpui mcp`, over real pipes, with no window. On Windows this
//! also shows that a windowed program still answers on its pipes.

use serde_json::{Value, json};
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Samo's answers to `asked`, by the order it gave them, with `home` as the person's home folder.
fn talk(home: &Path, asked: &[Value]) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut samo = Command::new(env!("CARGO_BIN_EXE_samo-gpui"))
        .arg("mcp")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home.join("Local"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = samo.stdin.take().ok_or("no input")?;
    for message in asked {
        writeln!(input, "{message}")?;
    }
    drop(input);
    let output = samo.wait_with_output()?;
    assert!(output.status.success(), "{:?}", output.status);
    let said = String::from_utf8(output.stdout)?;
    Ok(said
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?)
}

fn call(tool: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments } })
}

#[test]
fn an_agent_reads_what_samo_measured() -> Result<(), Box<dyn Error>> {
    let tmp = tempfile::tempdir()?;
    // The scanner's shape: on Windows the real path. On the Mac that is under /private, where Samo suggests nothing.
    let home = if cfg!(windows) {
        fs::canonicalize(tmp.path())?
    } else {
        tmp.path().to_path_buf()
    };
    let app = home.join("work").join("app");
    fs::create_dir_all(app.join("node_modules"))?;
    fs::write(app.join("package.json"), "{}")?;
    fs::write(app.join("node_modules").join("k.js"), vec![b'x'; 50_000])?;
    let hello = json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                        "params": { "protocolVersion": "2025-06-18" } });

    // Off, as Samo comes: it talks, but tells nothing.
    let got = talk(&home, &[hello.clone(), call("what_to_clear", json!({}))])?;
    assert_eq!(got[0]["result"]["serverInfo"]["name"], "samo");
    assert_eq!(got[1]["result"]["isError"], true);

    // On, with a first scan of the folder left by the app.
    let samo = if cfg!(windows) {
        home.join("Local").join("Samo")
    } else {
        home.join("Library/Application Support/Samo")
    };
    let scans = samo.join("Agents").join("scans");
    fs::create_dir_all(&scans)?;
    fs::write(samo.join("Agents").join("access.txt"), "on\n")?;
    let work = samo_domain::normalize_path(&home.join("work").to_string_lossy());
    fs::write(
        scans.join("first.json"),
        json!({ "format": 1, "scan": {
            "scan_id": "t", "root_path": work, "volume_name": "", "status": "completed",
            "started_at_ms": 1, "completed_at_ms": 1, "volume_total_bytes": 0, "volume_used_bytes": 0,
            "volume_free_bytes": 0, "scanned_bytes": 0, "scanned_files": 0, "unreadable_paths": 0,
            "categories": [], "largest_folders": [], "largest_files": [], "projects": [], "balls": [],
        }})
        .to_string(),
    )?;
    let got = talk(&home, &[call("measure_again", json!({ "folder": work }))])?;
    let measured = &got[0]["result"]["structuredContent"];
    assert_eq!(measured["can_clear"]["count"], 1, "{got:?}");
    let got = talk(&home, &[call("what_to_clear", json!({}))])?;
    let clear = &got[0]["result"]["structuredContent"];
    assert_eq!(
        clear["folders"][0]["path"],
        json!(format!("{work}/app/node_modules")),
        "{got:?}"
    );
    assert!(app.join("node_modules").join("k.js").is_file());
    Ok(())
}
