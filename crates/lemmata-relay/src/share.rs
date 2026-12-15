//! A share's saved state, its link and the words the interface uses for them.

use crate::Error;
use crate::crypto::Key;
use serde::{Deserialize, Serialize};

/// Where the relay Lemmata talks to lives unless the user points it at their own.
pub const DEFAULT_RELAY_URL: &str = "https://relay.lemmata.briggen.dev";

/// The privacy page of a relay, which the onboarding, Share and crash dialogs link to.
pub fn privacy_url(relay: &str) -> String {
    format!("{}/privacy", relay.trim_end_matches('/'))
}

/// A relay address as the interface keeps it: `http(s)://host[:port][/prefix]`, with no query,
/// fragment or trailing slash. Self-hosters may use a path prefix or a plain-http LAN address.
pub fn normalize_relay_url(text: &str) -> Result<String, Error> {
    let text = text.trim();
    let url = url::Url::parse(text)
        .map_err(|_| Error::BadUrl(format!("\"{text}\" is not a web address")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::BadUrl(
            "A relay address starts with https:// (or http:// on your own network).".into(),
        ));
    }
    let mut out = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    out.push_str(url.path().trim_end_matches('/'));
    Ok(out)
}

/// How long a share lives after it is created or updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Expiry {
    Day,
    Week,
    #[default]
    Fortnight,
    Month,
}

impl Expiry {
    pub const ALL: [Self; 4] = [Self::Day, Self::Week, Self::Fortnight, Self::Month];

    /// The `ttl_days` the relay accepts: 1, 7, 14 or 30.
    pub fn days(self) -> u32 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Fortnight => 14,
            Self::Month => 30,
        }
    }

    pub fn from_days(days: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.days() == days)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "1 day",
            Self::Week => "7 days",
            Self::Fortnight => "14 days (default)",
            Self::Month => "30 days",
        }
    }
}

/// What a project remembers about its active share. It sits in Lemmata's own settings, keyed by
/// project like the Zotero links, and never in the project folder: the folder gets committed and
/// zipped, and this holds the decryption key and the token that can replace or delete the share.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareRecord {
    pub share_id: String,
    /// `K`, the key in the link's `#k=` fragment (base64url).
    pub key: String,
    pub owner_token: String,
    pub revision: u32,
    /// Unix seconds.
    pub expires_at: i64,
    /// The lifetime picked when the share was made, reused by "Update shared copy".
    pub ttl_days: u32,
    /// The relay it lives on, even if the Preferences address changes later.
    pub relay_url: String,
    /// Set when the author gave a password: the salt in the relay's metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_salt: Option<String>,
    /// The key that actually encrypts when a password is set (the password itself is not kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_key: Option<String>,
    /// Where the next comment sync starts, as the relay gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_cursor: Option<String>,
    /// Ids of comments already imported, so a second sync adds nothing twice.
    #[serde(default)]
    pub imported: Vec<String>,
}

impl ShareRecord {
    pub fn link(&self) -> Result<String, Error> {
        Ok(share_url(
            &self.relay_url,
            &self.share_id,
            &Key::from_base64url(&self.key)?,
        ))
    }

    /// The key that encrypts PDFs and decrypts comments.
    pub fn encryption_key(&self) -> Result<Key, Error> {
        Key::from_base64url(self.effective_key.as_deref().unwrap_or(&self.key))
    }

    pub fn has_password(&self) -> bool {
        self.password_salt.is_some()
    }

    /// `Revision 2 · Expires in 12 days · 4 comments`
    pub fn status(&self, now: i64) -> String {
        let mut text = format!(
            "Revision {} · {}",
            self.revision,
            expires_in(self.expires_at, now)
        );
        if !self.imported.is_empty() {
            let n = self.imported.len();
            text.push_str(&format!(" · {n} comment{}", if n == 1 { "" } else { "s" }));
        }
        text
    }

    pub fn is_expired(&self, now: i64) -> bool {
        self.expires_at <= now
    }
}

/// `https://relay.lemmata.briggen.dev/s/{share_id}#k={base64url(K)}`: the key stays in the
/// fragment, which browsers never send to the server.
pub fn share_url(relay: &str, share_id: &str, key: &Key) -> String {
    format!(
        "{}/s/{}#k={}",
        relay.trim_end_matches('/'),
        share_id,
        key.to_base64url()
    )
}

/// The pieces of a link made by [`share_url`].
pub fn parse_share_url(link: &str) -> Result<(String, String, Key), Error> {
    let url = url::Url::parse(link).map_err(|_| Error::BadUrl("not a share link".into()))?;
    let key = url
        .fragment()
        .and_then(|f| f.split('&').find_map(|kv| kv.strip_prefix("k=")))
        .ok_or_else(|| Error::BadUrl("the link has no #k= key".into()))?;
    let path = url.path();
    let (prefix, id) = path
        .rsplit_once("/s/")
        .ok_or_else(|| Error::BadUrl("the link is not a /s/ share link".into()))?;
    let mut relay = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        relay.push_str(&format!(":{port}"));
    }
    relay.push_str(prefix);
    Ok((relay, id.to_owned(), Key::from_base64url(key)?))
}

/// `Expires in 12 days`, `Expires in 5 hours`, `Expired`.
pub fn expires_in(expires_at: i64, now: i64) -> String {
    let left = expires_at - now;
    if left <= 0 {
        return "Expired".into();
    }
    let hours = (left + 3599) / 3600;
    if hours < 24 {
        return format!(
            "Expires in {hours} hour{}",
            if hours == 1 { "" } else { "s" }
        );
    }
    let days = (left + 86_399) / 86_400;
    format!("Expires in {days} day{}", if days == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> ShareRecord {
        ShareRecord {
            share_id: "AbCd1234".into(),
            key: Key::from_bytes([1; 32]).to_base64url(),
            owner_token: "tok".into(),
            revision: 2,
            expires_at: 1_000_000 + 12 * 86_400,
            ttl_days: 14,
            relay_url: DEFAULT_RELAY_URL.into(),
            password_salt: None,
            effective_key: None,
            comment_cursor: None,
            imported: vec![],
        }
    }

    #[test]
    fn the_link_keeps_the_key_in_the_fragment() {
        let key = Key::from_bytes([0xAB; 32]);
        let link = share_url("https://relay.lemmata.briggen.dev/", "xyz", &key);
        assert_eq!(
            link,
            format!(
                "https://relay.lemmata.briggen.dev/s/xyz#k={}",
                key.to_base64url()
            )
        );
        // A browser sends everything but the fragment: the key is not in what the server gets.
        let sent = url::Url::parse(&link).unwrap();
        assert!(!sent.path().contains(&key.to_base64url()));
        assert!(sent.query().is_none());
        assert_eq!(
            sent.fragment().unwrap(),
            format!("k={}", key.to_base64url())
        );
    }

    #[test]
    fn a_link_parses_back_even_on_a_prefixed_relay() {
        let key = Key::random().unwrap();
        for relay in [
            "https://relay.example.org",
            "http://192.168.1.4:8080/lemmata-relay",
        ] {
            let (r, id, k) = parse_share_url(&share_url(relay, "id42", &key)).unwrap();
            assert_eq!((r.as_str(), id.as_str(), &k), (relay, "id42", &key));
        }
        assert!(parse_share_url("https://x.org/s/id").is_err(), "no key");
        assert!(parse_share_url("https://x.org/other#k=abc").is_err());
        assert!(parse_share_url("nonsense").is_err());
    }

    #[test]
    fn relay_addresses_are_cleaned_and_checked() {
        assert_eq!(
            normalize_relay_url("  https://relay.example.org/  ").unwrap(),
            "https://relay.example.org"
        );
        assert_eq!(
            normalize_relay_url("http://localhost:8080/relay/?x=1#f").unwrap(),
            "http://localhost:8080/relay"
        );
        assert!(normalize_relay_url("relay.example.org").is_err());
        assert!(normalize_relay_url("ftp://relay.example.org").is_err());
        assert!(normalize_relay_url("").is_err());
        assert_eq!(
            privacy_url("https://relay.lemmata.briggen.dev/"),
            "https://relay.lemmata.briggen.dev/privacy"
        );
    }

    #[test]
    fn expiry_choices_are_the_four_the_relay_takes_and_14_days_is_the_default() {
        assert_eq!(Expiry::default().days(), 14);
        assert_eq!(Expiry::ALL.map(Expiry::days), [1, 7, 14, 30]);
        assert_eq!(Expiry::from_days(30), Some(Expiry::Month));
        assert_eq!(Expiry::from_days(3), None);
    }

    #[test]
    fn the_status_line_names_revision_expiry_and_comments() {
        let now = 1_000_000;
        let mut r = record();
        assert_eq!(r.status(now), "Revision 2 · Expires in 12 days");
        r.imported = vec!["a".into()];
        assert_eq!(r.status(now), "Revision 2 · Expires in 12 days · 1 comment");
        r.imported = vec!["a".into(), "b".into(), "c".into(), "d".into()];
        assert_eq!(
            r.status(now),
            "Revision 2 · Expires in 12 days · 4 comments"
        );
    }

    #[test]
    fn expiry_wording_covers_days_hours_and_past() {
        assert_eq!(expires_in(100 + 86_400, 100), "Expires in 1 day");
        assert_eq!(expires_in(100 + 86_401, 100), "Expires in 2 days");
        assert_eq!(expires_in(100 + 3 * 3600, 100), "Expires in 3 hours");
        assert_eq!(expires_in(100 + 60, 100), "Expires in 1 hour");
        assert_eq!(expires_in(100, 100), "Expired");
        assert_eq!(expires_in(50, 100), "Expired");
    }

    #[test]
    fn the_record_links_and_chooses_its_key() {
        let mut r = record();
        let k = Key::from_base64url(&r.key).unwrap();
        assert_eq!(r.encryption_key().unwrap(), k);
        assert_eq!(
            r.link().unwrap(),
            share_url(DEFAULT_RELAY_URL, "AbCd1234", &k)
        );
        r.effective_key = Some(Key::from_bytes([2; 32]).to_base64url());
        assert_eq!(r.encryption_key().unwrap(), Key::from_bytes([2; 32]));
        // The link still carries K, not the derived key.
        assert!(r.link().unwrap().ends_with(&r.key));
    }

    #[test]
    fn the_record_survives_settings_json_and_old_files_without_new_fields() {
        let r = record();
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"shareId\""), "{json}");
        assert!(
            !json.contains("passwordSalt"),
            "unset options stay out: {json}"
        );
        assert_eq!(serde_json::from_str::<ShareRecord>(&json).unwrap(), r);
        let minimal = r#"{"shareId":"a","key":"k","ownerToken":"t","revision":1,"expiresAt":5,"ttlDays":7,"relayUrl":"https://x"}"#;
        let parsed: ShareRecord = serde_json::from_str(minimal).unwrap();
        assert!(parsed.imported.is_empty() && parsed.comment_cursor.is_none());
    }
}
