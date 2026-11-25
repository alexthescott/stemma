//! End to end: a real `stemma serve` process and the real `stemma login/whoami/logout` client.

use crate::common::*;
use std::path::Path;
use std::process::Output;

/// `stemma login <url> --user <user>`, the password on stdin, optionally naming the device.
fn login(url: &str, user: &str, password: &str, device: Option<&str>, client_dir: &Path) -> Output {
    let mut args = vec!["login", url, "--user", user, "--password-stdin"];
    if let Some(d) = device {
        args.extend(["--device", d]);
    }
    run(&args, client_dir, Some(&format!("{password}\n")))
}

#[test]
fn login_whoami_logout_against_a_real_server() {
    let (_tmp, client_dir, server) = start();
    let url = format!("http://127.0.0.1:{}", server.port);

    // Nothing signed in yet.
    let out = run(&["whoami"], &client_dir, None);
    assert!(!out.status.success());
    assert!(text(&out).contains("not signed in"), "{}", text(&out));

    // A wrong password stores nothing.
    let out = login(&url, "admin", "not the password", None, &client_dir);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("invalid name or password"),
        "{}",
        text(&out)
    );
    assert!(!client_dir.join("credentials.toml").exists());

    // The right one signs in and says so.
    let out = login(&url, "admin", PASSWORD, Some("test laptop"), &client_dir);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("Signed in") && text(&out).contains("test laptop"),
        "{}",
        text(&out)
    );
    let token = stored_token(&client_dir);
    assert!(token.starts_with("stm_") && token.len() == 68, "{token}");
    assert!(!text(&out).contains(&token), "the secret is never printed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(client_dir.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let out = run(&["whoami"], &client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("admin (admin)"), "{}", text(&out));

    // The server really knows this device, and the list never contains the secret.
    let (status, body) = raw(server.port, "GET", "/api/tokens", Some(&token));
    assert_eq!(status, 200);
    assert!(
        body.contains("test laptop") && !body.contains(&token),
        "{body}"
    );

    // Signing in again replaces this device's token instead of piling them up.
    let out = login(&url, "admin", PASSWORD, Some("test laptop"), &client_dir);
    assert!(out.status.success(), "{}", text(&out));
    let new_token = stored_token(&client_dir);
    assert_ne!(new_token, token);
    assert_eq!(
        raw(server.port, "GET", "/api/me", Some(&token)).0,
        401,
        "old token revoked"
    );
    let (_, body) = raw(server.port, "GET", "/api/tokens", Some(&new_token));
    assert_eq!(body.matches("\"name\"").count(), 1, "{body}");

    // Revoked on the server (e.g. from the Devices page): the client says what to do.
    assert_eq!(
        raw(
            server.port,
            "DELETE",
            "/api/tokens/current",
            Some(&new_token)
        )
        .0,
        200
    );
    let out = run(&["whoami"], &client_dir, None);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("no longer valid") && text(&out).contains("stemma login"),
        "{}",
        text(&out)
    );

    // Logout forgets the sign-in and revokes the token.
    let out = login(&url, "admin", PASSWORD, None, &client_dir);
    assert!(out.status.success(), "{}", text(&out));
    let live = stored_token(&client_dir);
    let out = run(&["logout"], &client_dir, None);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(raw(server.port, "GET", "/api/me", Some(&live)).0, 401);
    assert!(
        !std::fs::read_to_string(client_dir.join("credentials.toml"))
            .unwrap()
            .contains(&live)
    );
    assert!(!run(&["whoami"], &client_dir, None).status.success());
}

#[test]
fn the_client_refuses_cleartext_to_the_public_internet_and_reports_unreachable_servers() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("client");
    // No network is needed: this is refused before anything is sent.
    let out = login("http://files.example.com", "x", "pw", None, &dir);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("https://")
            && text(&out).contains("files.example.com")
            && !text(&out).contains("--insecure"),
        "{}",
        text(&out)
    );
    assert!(!dir.join("credentials.toml").exists());

    for bad in [
        "not-a-url",
        "ftp://x",
        "https://host/with/path",
        "https://user:pw@host",
    ] {
        let out = login(bad, "x", "pw", None, &dir);
        assert!(!out.status.success(), "{bad}");
    }

    // A private address that nothing listens on is a clear error, not a hang or a panic.
    let out = login("http://127.0.0.1:1", "x", "pw", None, &dir);
    assert!(!out.status.success());
    assert!(text(&out).contains("cannot reach"), "{}", text(&out));
}
