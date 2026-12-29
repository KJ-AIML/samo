//! The console can move folders to the Trash and end processes, and any website open in a browser can send requests
//! to this computer. So only the console's own page may call it (ADR-001 R32). Another program on this computer
//! still can: it could do the same without Samo.

use axum::Json;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use samo_primitives::ErrorCode;
use std::net::{Ipv4Addr, Ipv6Addr};

pub(crate) async fn only_its_own_page(request: Request, next: Next) -> Response {
    let mut response = match refusal(request.headers(), request.uri().path()) {
        None => next.run(request).await,
        Some(why) => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": { "code": ErrorCode::PermissionDenied, "message": why }
            })),
        )
            .into_response(),
    };
    // Nor may a website show the console inside itself and lead a click onto it.
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    response
}

/// Why this request isn't answered, if it isn't.
fn refusal(headers: &HeaderMap, path: &str) -> Option<&'static str> {
    // A website can point a name of its own at this computer (DNS rebinding), and its page then counts as the
    // console's own. It can't do that with an address or with `localhost`.
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| is_address_or_localhost(host))
    else {
        return Some("open the console by its address, such as http://127.0.0.1:7420");
    };
    if !path.starts_with("/api/") {
        return None;
    }
    let from_elsewhere = headers.get(header::ORIGIN).is_some_and(|origin| {
        origin
            .to_str()
            .ok()
            .and_then(|origin| origin.strip_prefix("http://"))
            .is_none_or(|origin| !origin.eq_ignore_ascii_case(host))
    }) || headers
        .get("sec-fetch-site")
        .is_some_and(|site| site != "same-origin" && site != "none");
    from_elsewhere.then_some("only the console's own page may do this")
}

fn is_address_or_localhost(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split_once(']').is_some_and(|(address, port)| {
            address.parse::<Ipv6Addr>().is_ok()
                && (port.is_empty() || port.strip_prefix(':').is_some_and(is_port))
        });
    }
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    port.is_none_or(is_port)
        && (name.eq_ignore_ascii_case("localhost") || name.parse::<Ipv4Addr>().is_ok())
}

fn is_port(port: &str) -> bool {
    port.parse::<u16>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(path: &str, sent: &[(&'static str, &'static str)]) -> bool {
        let headers: HeaderMap = sent
            .iter()
            .map(|(name, value)| {
                (
                    header::HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect();
        refusal(&headers, path).is_some()
    }

    #[test]
    fn the_consoles_own_page_and_programs_are_answered() {
        for host in [
            "127.0.0.1:7420",
            "localhost:5173",
            "LOCALHOST",
            "[::1]:7420",
        ] {
            assert!(!refused("/api/disk/scan", &[("host", host)]), "{host}");
        }
        assert!(!refused(
            "/api/disk/trash",
            &[
                ("host", "localhost:7420"),
                ("origin", "http://localhost:7420"),
                ("sec-fetch-site", "same-origin"),
            ]
        ));
        // A link from another site may open the console; it only can't act.
        let link = [("host", "127.0.0.1:7420"), ("sec-fetch-site", "cross-site")];
        assert!(!refused("/", &link));
        assert!(refused("/api/telemetry/live", &link));
    }

    #[test]
    fn other_origins_are_refused() {
        for origin in [
            "https://evil.example",
            "null",
            "http://localhost:3000",
            "http://localhost:7420",
            "https://127.0.0.1:7420",
            "http://127.0.0.1:74200",
        ] {
            let sent = [("host", "127.0.0.1:7420"), ("origin", origin)];
            assert!(refused("/api/disk/trash", &sent), "{origin}");
        }
        for site in ["cross-site", "same-site", "?"] {
            let sent = [("host", "127.0.0.1:7420"), ("sec-fetch-site", site)];
            assert!(refused("/api/disk/latest", &sent), "{site}");
        }
    }

    #[test]
    fn names_a_website_could_point_here_are_refused() {
        for host in [
            "evil.example:7420",
            "localhost.evil.example",
            "127.0.0.1.evil.example",
            "127.0.0.1:7420:1",
            "[::1].evil.example",
            "[evil.example]",
            "",
        ] {
            let origin = [("host", host)];
            assert!(refused("/", &origin), "{host}");
        }
        assert!(refused("/", &[]));
    }
}
