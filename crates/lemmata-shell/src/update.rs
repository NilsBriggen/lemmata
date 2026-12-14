//! The self-updater (Tauri's updater plugin): the manifest on lemmata.briggen.dev, which
//! redirects to the latest GitHub release (docs/website-handoff.md). Downloads are signed with the
//! same minisign key as before, so scripts/finalize-release.py and the release signing stay as
//! they are. The manifest only ever names stable releases.
//!
//! Beta updates (opt-in in the app) come from GitHub pre-releases instead: each beta release
//! carries its own `beta.json` in the same format, and the newest one is found through the GitHub
//! releases API. A beta user is offered whichever of the two is newer.

use base64::Engine;
use std::path::PathBuf;
use std::time::Duration;

const MANIFEST: &str = "https://lemmata.briggen.dev/update/latest.json";
/// The releases, pre-releases included, newest first; beta releases carry [`BETA_MANIFEST`].
const RELEASES: &str = "https://api.github.com/repos/NilsBriggen/lemmata/releases?per_page=10";
/// The updater manifest of a beta release (scripts/finalize-release.py).
const BETA_MANIFEST: &str = "beta.json";
/// The `pubkey` of the Tauri updater config: a minisign public key file, base64-encoded.
const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEJBNTI5M0JBMzY4N0VDOUQKUldTZDdJYzJ1cE5TdWh4c242bDZqdUxFY1VqclFadHZkTkpXMmJEQUYwdEUwSTRQb1N5eVpIdTIK";

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: String,
    pub url: String,
    pub signature: String,
}

/// What runs once Lemmata has quit: the new version, or on Windows its installer.
pub type AfterExit = (PathBuf, Vec<String>);

/// The manifest's name for this computer.
fn platform() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("macos", "aarch64") => "darwin-aarch64",
        ("macos", "x86_64") => "darwin-x86_64",
        ("windows", "x86_64") => "windows-x86_64",
        _ => return None,
    })
}

/// Maximum size of the JSON update manifest (1 MiB).
const MAX_MANIFEST: u64 = 1 << 20;

/// Hosts that an update download URL (and any HTTP redirect it returns) may contact.
fn is_allowed_download_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("github.com")
        || host.eq_ignore_ascii_case("objects.githubusercontent.com")
        || host.eq_ignore_ascii_case("release-assets.githubusercontent.com")
}

fn validate_download_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw)
        .map_err(|_| "The update download address is not a valid URL.".to_string())?;
    if parsed.scheme() != "https" {
        return Err("Refusing to download an update over an insecure connection.".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some() {
        return Err("The update download address is not allowed.".into());
    }
    match parsed.host() {
        Some(url::Host::Domain(host)) if is_allowed_download_host(host) => Ok(parsed),
        _ => Err("The update download address is not on an allowed release host.".into()),
    }
}

/// Pooled download client whose redirect policy refuses redirects off HTTPS or off the allowlisted
/// release hosts. Never caches `Err`.
fn download_client() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<std::sync::Mutex<Option<reqwest::Client>>> =
        std::sync::OnceLock::new();
    crate::install_rustls_provider();
    let slot = CLIENT.get_or_init(Default::default);
    if let Some(c) = slot.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(c);
    }
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Err(reason) = validate_download_url(attempt.url().as_str()) {
            return attempt.error(reason);
        }
        attempt.follow()
    });
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30 * 60))
        .redirect(policy)
        .user_agent(concat!("Lemmata/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(client.clone());
    Ok(client)
}

/// The update `manifest` offers `platform`, if it is newer than `current`.
fn pick(manifest: &[u8], platform: &str, current: &str) -> Result<Option<Update>, String> {
    let bad = || "The update information can't be read.".to_string();
    let m: serde_json::Value = serde_json::from_slice(manifest).map_err(|_| bad())?;
    let version = m["version"]
        .as_str()
        .ok_or_else(bad)?
        .trim_start_matches('v');
    let parse = |v: &str| semver::Version::parse(v).map_err(|_| bad());
    if parse(version)? <= parse(current)? {
        return Ok(None);
    }
    let p = &m["platforms"][platform];
    let (Some(url), Some(signature)) = (p["url"].as_str(), p["signature"].as_str()) else {
        return Err(format!(
            "Lemmata {version} has no download for this computer yet."
        ));
    };
    validate_download_url(url)?;
    Ok(Some(Update {
        version: version.to_owned(),
        url: url.to_owned(),
        signature: signature.to_owned(),
    }))
}

/// When this version's release commit was made (seconds since 1970), set by the release build.
/// An update must have been signed after it: the manifest isn't signed, so without this check
/// whoever controls it could offer an older, validly signed build as the newer version.
fn released() -> u64 {
    option_env!("LEMMATA_RELEASE_EPOCH")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// An update is never more than this; a server that sends more is not the release.
const MAX_DOWNLOAD: u64 = 1 << 30;

/// `signature` and `key` as the manifest and the config hold them: base64 of minisign's files.
/// `not_before`: the signature's signed timestamp must be later than this.
fn verify(data: &[u8], signature: &str, key: &str, not_before: u64) -> Result<(), String> {
    let bad = || "The download's signature doesn't match, so it was not installed.".to_string();
    let text = |s: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(bad)
    };
    let key = minisign_verify::PublicKey::decode(&text(key)?).map_err(|_| bad())?;
    let sig = minisign_verify::Signature::decode(&text(signature)?).map_err(|_| bad())?;
    // Legacy (not prehashed) signatures too, as Tauri's updater accepted them.
    key.verify(data, &sig, true).map_err(|_| bad())?;
    // "timestamp:1794158560\tfile:…", covered by the signature's global part.
    let signed = sig
        .trusted_comment()
        .split('\t')
        .find_map(|f| f.strip_prefix("timestamp:"))
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if signed <= not_before {
        return Err(
            "The download is an older version than this one, so it was not installed.".into(),
        );
    }
    Ok(())
}

fn offline(e: reqwest::Error) -> String {
    format!("Couldn't reach lemmata.briggen.dev ({e}). Check your internet connection.")
}

/// Up to `cap` bytes from `url`.
async fn fetch(url: &str, cap: u64) -> Result<Vec<u8>, String> {
    let mut res = crate::http_client(Duration::from_secs(30))?
        .get(url)
        .header("Accept", "application/vnd.github+json, application/json")
        .send()
        .await
        .map_err(offline)?;
    if !res.status().is_success() {
        return Err(format!("The update server answered {}.", res.status()));
    }
    let too_big = || "The update information is unexpectedly large.".to_string();
    if res.content_length().is_some_and(|n| n > cap) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(offline)? {
        body.extend_from_slice(&chunk);
        if body.len() as u64 > cap {
            return Err(too_big());
        }
    }
    Ok(body)
}

/// The `beta.json` of the newest beta release in the GitHub `releases` list, if any.
fn newest_beta_manifest(releases: &[u8]) -> Result<Option<String>, String> {
    let list: serde_json::Value =
        serde_json::from_slice(releases).map_err(|_| "The beta releases can't be read.")?;
    let newest = list
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["prerelease"].as_bool() == Some(true) && r["draft"].as_bool() != Some(true))
        .filter_map(|r| {
            let version =
                semver::Version::parse(r["tag_name"].as_str()?.trim_start_matches('v')).ok()?;
            let url = r["assets"]
                .as_array()?
                .iter()
                .find(|a| a["name"].as_str() == Some(BETA_MANIFEST))?["browser_download_url"]
                .as_str()?
                .to_owned();
            Some((version, url))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    match newest {
        Some((_, url)) => validate_download_url(&url).map(|u| Some(u.into())),
        None => Ok(None),
    }
}

/// The newer of two offers.
fn newer(a: Option<Update>, b: Option<Update>) -> Option<Update> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let v = |u: &Update| semver::Version::parse(&u.version).ok();
            Some(if v(&b) > v(&a) { b } else { a })
        }
        (a, b) => a.or(b),
    }
}

/// The newer release, if there is one. `current` is this build's version; with `beta`, beta
/// releases count too (whichever of the newest beta and the newest stable release is newer).
pub async fn check(current: &str, beta: bool) -> Result<Option<Update>, String> {
    let platform = platform().ok_or("There are no updates for this computer.")?;
    // Tauri's updater replaced only the AppImage; .deb and .rpm installs update with the system.
    if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_none() {
        return Err("This Lemmata was installed by a package manager: update it there.".into());
    }
    let stable = pick(&fetch(MANIFEST, MAX_MANIFEST).await?, platform, current)?;
    if !beta {
        return Ok(stable);
    }
    // The list holds release notes too: more room than one manifest.
    let releases = fetch(RELEASES, 8 * MAX_MANIFEST).await?;
    let beta = match newest_beta_manifest(&releases)? {
        Some(url) => pick(&fetch(&url, MAX_MANIFEST).await?, platform, current)?,
        None => None,
    };
    Ok(newer(stable, beta))
}

/// Downloads the update, checks its signature and puts it in place. `progress` gets the
/// fraction done.
pub async fn install(u: &Update, progress: impl Fn(f32)) -> Result<AfterExit, String> {
    validate_download_url(&u.url)?;
    let mut res = download_client()?
        .get(&u.url)
        .send()
        .await
        .map_err(offline)?;
    if !res.status().is_success() {
        return Err(format!("The download answered {}.", res.status()));
    }
    let too_big = || "The download is far larger than an update, so it was stopped.".to_string();
    if res.content_length().is_some_and(|n| n > MAX_DOWNLOAD) {
        return Err(too_big());
    }
    let total = res.content_length().unwrap_or(0) as f32;
    let mut data = Vec::with_capacity(res.content_length().unwrap_or(0).min(MAX_DOWNLOAD) as usize);
    while let Some(chunk) = res.chunk().await.map_err(offline)? {
        data.extend_from_slice(&chunk);
        if data.len() as u64 > MAX_DOWNLOAD {
            return Err(too_big());
        }
        if total > 0.0 {
            progress(data.len() as f32 / total);
        }
    }
    verify(&data, &u.signature, PUBLIC_KEY, released())?;
    let version = u.version.clone();
    tokio::task::spawn_blocking(move || put_in_place(&data, &version))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn put_in_place_at(target: &std::path::Path, data: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let _ = target.parent().ok_or("The AppImage has no folder.")?;
    let mut staged = lemmata_env::fs::stage(target, data)
        .map_err(|e| format!("Couldn't replace {}: {e}", target.display()))?;
    staged
        .set_permissions(std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("Couldn't replace {}: {e}", target.display()))?;
    staged
        .commit()
        .map_err(|e| format!("Couldn't replace {}: {e}", target.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn put_in_place(data: &[u8], _version: &str) -> Result<AfterExit, String> {
    let target = PathBuf::from(std::env::var_os("APPIMAGE").ok_or("Not an AppImage.")?);
    put_in_place_at(&target, data)?;
    Ok((target, Vec::new()))
}

#[cfg(target_os = "macos")]
fn put_in_place(data: &[u8], _version: &str) -> Result<AfterExit, String> {
    // …/Lemmata.app/Contents/MacOS/lemmata-app
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app = exe
        .ancestors()
        .nth(3)
        .filter(|a| a.extension().is_some_and(|e| e == "app"))
        .ok_or("Lemmata isn't running from an app bundle.")?
        .to_path_buf();
    let dir = app.parent().ok_or("The app has no folder.")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work = dir.join(format!(".lemmata-update-{}-{stamp:x}", std::process::id()));
    std::fs::create_dir(&work).map_err(|e| format!("Couldn't replace {}: {e}", app.display()))?;
    let result = (|| {
        let archive = work.join("update.tar.gz");
        lemmata_env::fs::write_atomic(&archive, data).map_err(|e| e.to_string())?;
        let args = [
            std::ffi::OsString::from("-xzf"),
            archive.into(),
            "-C".into(),
            work.clone().into(),
        ];
        lemmata_tex::tectonic::run_tool("tar", &args.iter().collect::<Vec<_>>())?;
        let new = std::fs::read_dir(&work)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .ok_or("The download holds no app.")?;
        swap(&app, &new, &work.join("old.app"), |a, b| {
            std::fs::rename(a, b)
        })
    })();
    // The old app may still be in the work folder (the swap couldn't put it back): keep it then.
    if !work.join("old.app").exists() {
        let _ = std::fs::remove_dir_all(&work);
    }
    result.map_err(|e| format!("Couldn't replace {}: {e}", app.display()))?;
    Ok((
        "open".into(),
        vec!["-n".into(), app.to_string_lossy().into_owned()],
    ))
}

/// Puts `new` where `app` is, the old one moved to `old` first and back again if that fails. When
/// even that fails, the old app stays at `old` and the message says where.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn swap(
    app: &std::path::Path,
    new: &std::path::Path,
    old: &std::path::Path,
    rename: impl Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> Result<(), String> {
    rename(app, old).map_err(|e| e.to_string())?;
    if let Err(e) = rename(new, app) {
        return match rename(old, app) {
            Ok(()) => Err(e.to_string()),
            Err(back) => Err(format!(
                "{e}; the previous Lemmata couldn't be put back ({back}) and is at {}",
                old.display()
            )),
        };
    }
    let _ = std::fs::remove_dir_all(old);
    Ok(())
}

#[cfg(windows)]
fn put_in_place(data: &[u8], version: &str) -> Result<AfterExit, String> {
    use std::io::Write;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("lemmata-update-{}-{stamp:x}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let setup = dir.join(format!("Lemmata_{version}_setup.exe"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&setup)
        .map_err(|e| e.to_string())?;
    file.write_all(data).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    // Verified against cargo-packager's NSIS template: /P enables PassiveMode and /R launches
    // the updated binary on `.onInstSuccess` when PassiveMode is set.
    Ok((setup, vec!["/P".into(), "/R".into()]))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn put_in_place(_: &[u8], _: &str) -> Result<AfterExit, String> {
    Err("There are no updates for this computer.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A throwaway key and its signature of DATA, made like Tauri's signer (prehashed).
    const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDExODA0RkI3OTc4NDA3RTYKUldUbUI0U1h0MCtBRWEvQkhFOTYwVEIxbmU1MmN4bVhaMWFsa1FndExGbVJmYVFGNUY0a2VueHoK";
    const SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUbUI0U1h0MCtBRVkwMmVBMmE4elFEZEQ4WXRDR3lId0ZBRFVLMzRWYXViRmI3Wi8yUCszWVkvTW1vNktnOFFWMkNoSmsxOG9mMEZ4R2M3ZW1wV3E5VUlZK1prVzhWUndjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzAwMDAwMDAwCWZpbGU6dGVzdC5BcHBJbWFnZQpNUHNuWVZlMVNGazludFd0MEZPRDlZdUh4eGM5QWhwVVdKQzRsSlAwY01PUzBmejExZnVGelQzZXd0QjVaWGVmeUdRSkh5TWg2THdGN3VhRHhGOWlEdz09Cg==";
    const DATA: &[u8] = b"Lemmata update test\n";

    #[test]
    fn only_a_signed_download_passes() {
        verify(DATA, SIG, KEY, 0).unwrap();
        assert!(
            verify(b"Lemmata update tesT\n", SIG, KEY, 0).is_err(),
            "changed bytes"
        );
        assert!(verify(DATA, SIG, PUBLIC_KEY, 0).is_err(), "another key");
        assert!(verify(DATA, "garbage", KEY, 0).is_err());
        // Signed at 1700000000: older than a version released after that.
        verify(DATA, SIG, KEY, 1_699_999_999).unwrap();
        let e = verify(DATA, SIG, KEY, 1_700_000_000).unwrap_err();
        assert!(e.contains("older version"), "{e}");
    }

    #[test]
    fn a_failed_swap_puts_the_old_app_back_or_says_where_it_is() {
        use std::cell::Cell;
        use std::path::Path;
        let d = crate::test_support::tempdir().unwrap();
        let (app, new, old) = (
            d.path().join("Lemmata.app"),
            d.path().join("new.app"),
            d.path().join("old.app"),
        );
        let setup = || {
            let _ = std::fs::remove_dir_all(&app);
            let _ = std::fs::remove_dir_all(&old);
            std::fs::create_dir_all(app.join("v1")).unwrap();
            std::fs::create_dir_all(new.join("v2")).unwrap();
        };
        // The second rename (new into place) fails: the old app goes back.
        setup();
        let n = Cell::new(0);
        let fail_second = |a: &Path, b: &Path| {
            n.set(n.get() + 1);
            if n.get() == 2 {
                Err(std::io::Error::other("busy"))
            } else {
                std::fs::rename(a, b)
            }
        };
        assert!(swap(&app, &new, &old, fail_second).is_err());
        assert!(app.join("v1").is_dir(), "the old app is back");
        // Putting it back fails too: it stays at `old`, and the message says so.
        setup();
        let n = Cell::new(0);
        let fail_after_first = |a: &Path, b: &Path| {
            n.set(n.get() + 1);
            if n.get() >= 2 {
                Err(std::io::Error::other("busy"))
            } else {
                std::fs::rename(a, b)
            }
        };
        let e = swap(&app, &new, &old, fail_after_first).unwrap_err();
        assert!(old.join("v1").is_dir(), "the old app is kept");
        assert!(e.contains(&old.display().to_string()), "{e}");
        // Both work: the new app is in place and the old one gone.
        setup();
        swap(&app, &new, &old, |a, b| std::fs::rename(a, b)).unwrap();
        assert!(app.join("v2").is_dir() && !old.exists());
    }

    #[test]
    fn picks_a_newer_version_for_this_platform() {
        let url = "https://github.com/NilsBriggen/lemmata/releases/download/v2.3.0/a.AppImage";
        let m = format!(
            r#"{{"version":"v2.3.0","notes":"","platforms":{{"linux-x86_64":{{"url":"{url}","signature":"s"}}}}}}"#
        );
        let m = m.as_bytes();
        let u = pick(m, "linux-x86_64", "2.2.1").unwrap().unwrap();
        assert_eq!((u.version.as_str(), u.url.as_str()), ("2.3.0", url));
        assert_eq!(
            pick(m, "linux-x86_64", "2.3.0").unwrap(),
            None,
            "same version"
        );
        assert_eq!(pick(m, "linux-x86_64", "2.4.0").unwrap(), None, "older");
        assert!(
            pick(m, "linux-x86_64", "2.3.0-rc.1").unwrap().is_some(),
            "an rc moves on to its release"
        );
        assert!(
            pick(m, "windows-x86_64", "2.2.1")
                .unwrap_err()
                .contains("no download")
        );
        assert!(pick(b"<html>", "linux-x86_64", "2.2.1").is_err());
    }

    #[test]
    fn the_newest_beta_release_with_a_manifest_is_found() {
        let base = "https://github.com/NilsBriggen/lemmata/releases/download";
        let list = format!(
            r#"[
            {{"tag_name":"v4.6.0","prerelease":false,"draft":false,"assets":[{{"name":"latest.json","browser_download_url":"{base}/v4.6.0/latest.json"}}]}},
            {{"tag_name":"v4.7.0-beta.1","prerelease":true,"draft":false,"assets":[{{"name":"beta.json","browser_download_url":"{base}/v4.7.0-beta.1/beta.json"}}]}},
            {{"tag_name":"v4.7.0-beta.2","prerelease":true,"draft":false,"assets":[{{"name":"beta.json","browser_download_url":"{base}/v4.7.0-beta.2/beta.json"}}]}},
            {{"tag_name":"v4.8.0-beta.1","prerelease":true,"draft":true,"assets":[{{"name":"beta.json","browser_download_url":"{base}/v4.8.0-beta.1/beta.json"}}]}},
            {{"tag_name":"v3.0.0-rc.4","prerelease":true,"draft":false,"assets":[]}}
        ]"#
        );
        assert_eq!(
            newest_beta_manifest(list.as_bytes()).unwrap().as_deref(),
            Some(format!("{base}/v4.7.0-beta.2/beta.json").as_str()),
            "the newest published pre-release that has one; drafts don't count"
        );
        assert_eq!(newest_beta_manifest(b"[]").unwrap(), None);
        let off = r#"[{"tag_name":"v9.0.0-beta.1","prerelease":true,"assets":[{"name":"beta.json","browser_download_url":"https://evil.example/beta.json"}]}]"#;
        assert!(newest_beta_manifest(off.as_bytes()).is_err(), "off GitHub");
    }

    #[test]
    fn a_beta_user_gets_the_newer_of_beta_and_stable() {
        let u = |v: &str| {
            Some(Update {
                version: v.into(),
                url: String::new(),
                signature: String::new(),
            })
        };
        let v = |o: Option<Update>| o.map(|u| u.version);
        assert_eq!(
            v(newer(u("4.6.0"), u("4.7.0-beta.1"))).as_deref(),
            Some("4.7.0-beta.1")
        );
        assert_eq!(
            v(newer(u("4.7.0"), u("4.7.0-beta.3"))).as_deref(),
            Some("4.7.0"),
            "the release beats its betas"
        );
        assert_eq!(
            v(newer(None, u("4.7.0-beta.1"))).as_deref(),
            Some("4.7.0-beta.1")
        );
        assert_eq!(v(newer(u("4.6.0"), None)).as_deref(), Some("4.6.0"));
        assert_eq!(newer(None, None), None);
    }

    #[test]
    fn download_url_requires_https_on_allowlisted_hosts() {
        for good in [
            "https://github.com/NilsBriggen/lemmata/releases/download/v4.2.2/Lemmata.AppImage",
            "https://objects.githubusercontent.com/github-production-release-asset-1/asset",
            "https://release-assets.githubusercontent.com/github-production-release-asset-1/asset",
        ] {
            assert!(validate_download_url(good).is_ok(), "rejected {good}");
        }
        for bad in [
            "http://127.0.0.1:8080/update",
            "http://github.com/NilsBriggen/lemmata/releases/download/v4.2.2/Lemmata.AppImage",
            "file:///etc/passwd",
            "https://evil.example/Lemmata.AppImage",
            "https://github.com.evil.example/Lemmata.AppImage",
            "https://user:pass@github.com/NilsBriggen/lemmata/releases/download/v4.2.2/a",
            "https://github.com:8443/NilsBriggen/lemmata/releases/download/v4.2.2/a",
            "not a url",
        ] {
            assert!(validate_download_url(bad).is_err(), "accepted {bad}");
            let m = format!(
                r#"{{"version":"v9.9.9","notes":"","platforms":{{"linux-x86_64":{{"url":"{bad}","signature":"s"}}}}}}"#
            );
            assert!(
                pick(m.as_bytes(), "linux-x86_64", "1.0.0").is_err(),
                "pick accepted {bad}"
            );
        }
    }

    #[tokio::test]
    async fn install_rejects_disallowed_url_before_connecting() {
        let u = Update {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:1/evil.AppImage".into(),
            signature: SIG.into(),
        };
        let err = install(&u, |_| {}).await.unwrap_err();
        assert!(err.contains("insecure"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn put_in_place_ignores_planted_predictable_symlink_and_sets_0755() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_support::tempdir().unwrap();
        let outside = crate::test_support::tempdir().unwrap();
        let victim = outside.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let target = dir.path().join("Lemmata.AppImage");
        std::fs::write(&target, b"old").unwrap();
        // Plant the old predictable temp symlink name.
        let planted = dir
            .path()
            .join(format!(".lemmata-update-{}", std::process::id()));
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        put_in_place_at(&target, b"new-appimage").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-appimage");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    }
}
