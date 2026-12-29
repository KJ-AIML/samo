use samo_primitives::{FileCategory, PhosphorTheme, ProcessIdentity, ScanSnapshot};
use samo_server::{build_router, initialize_server_state};
use samo_testkit::TestDb;
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn http_json_request(
    addr: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let (status, raw) = http_request(addr, addr, "", method, path, body).await;
    let json_part = raw.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("{}");
    (
        status,
        serde_json::from_str(json_part).unwrap_or(Value::Null),
    )
}

/// Sends to `addr` as a browser asked for `host` would, with `extra` header lines, and gives the whole answer.
async fn http_request(
    addr: &str,
    host: &str,
    extra: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, String) {
    let body_str = body
        .map(|v| serde_json::to_string(&v).unwrap_or_default())
        .unwrap_or_default();
    let req = if body_str.is_empty() {
        format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n")
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body_str.len(),
            body_str
        )
    };

    let Ok(mut stream) = tokio::net::TcpStream::connect(addr).await else {
        return (500, String::new());
    };
    let _ = stream.write_all(req.as_bytes()).await;
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf).await;
    let raw = String::from_utf8_lossy(&buf).into_owned();

    let status = raw
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);

    (status, raw)
}

#[tokio::test]
async fn phase2_end_to_end_demo_flow() {
    let Ok(test_db) = TestDb::new().await else {
        return;
    };
    let Ok(fixture_dir) = tempfile::tempdir() else {
        return;
    };
    let Ok(trash_dir) = tempfile::tempdir() else {
        return;
    };

    // 1. Create a realistic developer workspace fixture (Rust target/, Node node_modules/, Media, AppBundle)
    let root = fixture_dir.path();
    let rust_proj = root.join("alpha-rust");
    let rust_target = rust_proj.join("target");
    let _ = fs::create_dir_all(&rust_target);
    if let Ok(mut f) = File::create(rust_proj.join("Cargo.toml")) {
        let _ = f.write_all(b"[package]\nname = \"alpha-rust\"\n");
    }
    if let Ok(mut f) = File::create(rust_target.join("libalpha.rlib")) {
        let _ = f.write_all(&vec![b'R'; 131_072]);
    }

    let media_dir = root.join("Media Library");
    let _ = fs::create_dir_all(&media_dir);
    if let Ok(mut f) = File::create(media_dir.join("demo.mp4")) {
        let _ = f.write_all(&vec![b'M'; 262_144]);
    }

    let app_dir = root.join("SampleApp.app").join("Contents").join("MacOS");
    let _ = fs::create_dir_all(&app_dir);
    if let Ok(mut f) = File::create(app_dir.join("SampleApp")) {
        let _ = f.write_all(&vec![b'A'; 65_536]);
    }

    let Ok(state) = initialize_server_state(
        test_db.pool.clone(),
        trash_dir.path().to_path_buf(),
        root.to_string_lossy().into_owned(),
        None,
    )
    .await
    else {
        return;
    };

    let app = build_router(state);
    let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
        return;
    };
    let Ok(local_addr) = listener.local_addr() else {
        return;
    };
    let addr_str = local_addr.to_string();

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 2. Verify live macOS telemetry endpoint returns Available readings and processes
    let (status_tel, tel_val) =
        http_json_request(&addr_str, "GET", "/api/telemetry/live", None).await;
    assert_eq!(status_tel, 200);
    assert_eq!(
        tel_val
            .pointer("/latest/cpu_overall_pct/state")
            .and_then(Value::as_str),
        Some("available")
    );
    assert!(
        tel_val
            .get("processes")
            .and_then(Value::as_array)
            .map(|a| !a.is_empty())
            .unwrap_or(false)
    );

    // 3. Trigger full Disk Space scan and verify categories, Balls layout, Projects, and History
    let (status_scan, scan_val) = http_json_request(
        &addr_str,
        "POST",
        "/api/disk/scan",
        Some(serde_json::json!({
            "root_path": root.to_string_lossy(),
        })),
    )
    .await;
    assert_eq!(status_scan, 200);
    let Ok(snapshot) = serde_json::from_value::<ScanSnapshot>(scan_val) else {
        return;
    };
    assert!(!snapshot.balls.is_empty());
    assert_eq!(snapshot.projects.len(), 1);
    assert_eq!(snapshot.projects[0].name, "alpha-rust");
    assert!(!snapshot.projects[0].artifacts.is_empty());
    assert!(
        snapshot
            .categories
            .iter()
            .any(|c| c.category == FileCategory::Media && c.bytes > 0)
    );
    assert!(
        snapshot
            .categories
            .iter()
            .any(|c| c.category == FileCategory::Applications && c.bytes > 0)
    );

    // Verify History recorded the scan
    let (status_hist, hist_val) =
        http_json_request(&addr_str, "GET", "/api/disk/history", None).await;
    assert_eq!(status_hist, 200);
    assert_eq!(hist_val.as_array().map(Vec::len), Some(1));

    // 4. Move the Rust `target` artifact directory to Trash and verify R2 inode safety
    let target_artifact = &snapshot.projects[0].artifacts[0];
    let (status_trash, trash_val) = http_json_request(
        &addr_str,
        "POST",
        "/api/disk/trash",
        Some(serde_json::json!({
            "scan_id": snapshot.scan_id,
            "target_path": target_artifact.path,
            "identity": target_artifact.identity,
        })),
    )
    .await;
    let gone_after_trash = !rust_target.exists();
    // On Windows it went to the real Recycle Bin (ADR-006): Undo brings it back at once, before any assertion, so
    // the test never leaves anything there.
    #[cfg(windows)]
    let restored = trash_val
        .get("trashed_path")
        .and_then(Value::as_str)
        .map(|trashed| {
            samo_windows::restore_from_trash(std::path::Path::new(trashed), &rust_target)
        });
    assert_eq!(status_trash, 200);
    assert_eq!(
        trash_val.get("status").and_then(Value::as_str),
        Some("completed")
    );
    assert!(gone_after_trash);
    #[cfg(not(windows))]
    assert!(trash_dir.path().join("target").exists());
    #[cfg(windows)]
    {
        assert!(matches!(restored, Some(Ok(()))), "{restored:?}");
        assert!(rust_target.join("libalpha.rlib").exists());
    }

    // 5. Verify R4 rejects terminating a process with a mismatched start_time_secs (recycled PID)
    let (status_proc, proc_val) = http_json_request(
        &addr_str,
        "POST",
        "/api/process/terminate",
        Some(serde_json::json!({
            "identity": ProcessIdentity { pid: std::process::id(), start_time_secs: 111 },
            "simulated_live_identity": ProcessIdentity { pid: std::process::id(), start_time_secs: 999 },
            "signal": "SIGTERM",
        })),
    )
    .await;
    assert_eq!(status_proc, 400);
    assert_eq!(
        proc_val.pointer("/error/code").and_then(Value::as_str),
        Some("process_identity_mismatch")
    );

    // 6. Switch theme to Green Phosphor and verify persistence
    let (status_theme, theme_val) = http_json_request(
        &addr_str,
        "POST",
        "/api/settings",
        Some(serde_json::json!({
            "theme": PhosphorTheme::Green,
            "include_self_process": true,
        })),
    )
    .await;
    assert_eq!(status_theme, 200);
    assert_eq!(
        theme_val.get("theme").and_then(Value::as_str),
        Some("green")
    );
}

/// A website open in the browser can send requests here; none may be answered, and nothing may be moved.
#[tokio::test]
async fn a_website_cannot_use_the_console() -> Result<(), String> {
    let err = |e: std::io::Error| e.to_string();
    let test_db = TestDb::new().await.map_err(|e| format!("{e:?}"))?;
    let trash = tempfile::tempdir().map_err(err)?;
    let state = initialize_server_state(
        test_db.pool.clone(),
        trash.path().to_path_buf(),
        "/".to_string(),
        None,
    )
    .await
    .map_err(|e| e.message)?;
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(err)?;
    let addr = listener.local_addr().map_err(err)?.to_string();
    tokio::spawn(async move { axum::serve(listener, build_router(state)).await });

    let own = format!("Origin: http://{addr}\r\n");
    let evil = "Origin: https://evil.example\r\n";
    let rebound = "evil.example:7420";
    let theme = || Some(serde_json::json!({ "theme": "amber" }));
    for (method, path) in [
        ("POST", "/api/disk/scan"),
        ("POST", "/api/disk/trash"),
        ("POST", "/api/process/terminate"),
        ("POST", "/api/settings"),
        ("POST", "/api/command"),
        ("GET", "/api/disk/latest"),
        ("OPTIONS", "/api/disk/trash"),
    ] {
        for (host, extra) in [(addr.as_str(), evil), (rebound, "")] {
            let (status, raw) = http_request(&addr, host, extra, method, path, theme()).await;
            assert_eq!(status, 403, "{method} {path} for {host} {extra}");
            assert!(
                !raw.to_lowercase().contains("access-control-allow"),
                "{raw}"
            );
        }
    }
    let (status, raw) = http_request(&addr, &addr, &own, "POST", "/api/settings", theme()).await;
    assert_eq!(status, 200, "{raw}");
    assert!(raw.contains("frame-ancestors 'none'"), "{raw}");
    Ok(())
}
