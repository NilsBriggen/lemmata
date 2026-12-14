//! Reviewer comments: what the relay stores (ciphertext) and what Lemmata imports (text).
//!
//! A comment is posted from the browser viewer as `{ comment_id, revision, nonce, ciphertext }`;
//! the ciphertext is AES-256-GCM over the JSON of [`CommentBody`], under the share's key.
//! Anyone can post to the relay, so a comment that does not decrypt is dropped, not shown.

use crate::Error;
use crate::crypto::{self, Key};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Longest comment text kept (the relay limits a comment to 8 KB of ciphertext anyway).
const MAX_BODY_CHARS: usize = 8_000;

/// One comment as the relay stores and serves it (`seq` and `created_at` are what the relay
/// adds when it lists them; they are not part of what a reviewer posts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncryptedComment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    pub comment_id: String,
    /// The revision of the shared PDF the reviewer was reading.
    #[serde(default)]
    pub revision: u32,
    /// base64url, 96 bits.
    pub nonce: String,
    /// base64url, ciphertext followed by the tag.
    pub ciphertext: String,
    /// When the relay received it, Unix seconds. Plain metadata, not trusted: the comment's own
    /// (encrypted) `created_at` is what Lemmata shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
}

/// What the reviewer wrote, as encrypted: `{ author, page, x, y, quote?, body, created_at }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommentBody {
    #[serde(default)]
    pub author: String,
    /// 1-based page of the shared PDF.
    pub page: u32,
    /// Position on the page as a **fraction (0-1) of its width and height from the top-left**
    /// (`docs/CRYPTO.md` in lemmata-relay). [`Comment::point_on`] turns it into PDF points.
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub body: String,
    /// Milliseconds since the epoch (seconds are accepted too).
    #[serde(default)]
    pub created_at: f64,
}

/// A decrypted comment.
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub comment_id: String,
    pub revision: u32,
    pub author: String,
    pub page: u32,
    /// Fractions of the page's width and height from its top-left, clamped to 0-1.
    pub x: f64,
    pub y: f64,
    pub quote: Option<String>,
    pub body: String,
    /// Milliseconds since the epoch; 0 when the reviewer's browser sent none.
    pub created_ms: f64,
}

impl Comment {
    /// Where the comment sits in PDF points from the page's top-left (what SyncTeX takes), given
    /// that page's size in points. `None` when the size is not known, so the caller falls back to
    /// "page N, first line" instead of guessing a spot.
    pub fn point_on(&self, page_size: Option<(f64, f64)>) -> Option<(f64, f64)> {
        let (w, h) =
            page_size.filter(|(w, h)| w.is_finite() && h.is_finite() && *w > 0.0 && *h > 0.0)?;
        Some((self.x * w, self.y * h))
    }
}

/// What the interface does with one sync's results.
#[derive(Debug, Default, PartialEq)]
pub struct Decrypted {
    pub comments: Vec<Comment>,
    /// Comments that did not decrypt (posted by someone without the key, or damaged).
    pub rejected: usize,
}

pub fn encrypt_comment(
    key: &Key,
    comment_id: &str,
    revision: u32,
    body: &CommentBody,
) -> Result<EncryptedComment, Error> {
    let json = serde_json::to_vec(body).map_err(|e| Error::Protocol(e.to_string()))?;
    let sealed = crypto::seal(key, &json)?;
    Ok(EncryptedComment {
        seq: None,
        comment_id: comment_id.to_owned(),
        revision,
        nonce: crypto::encode_b64(&sealed.nonce),
        ciphertext: crypto::encode_b64(&sealed.ciphertext),
        created_at: None,
    })
}

pub fn decrypt_comment(key: &Key, c: &EncryptedComment) -> Result<Comment, Error> {
    let plain = crypto::open(
        key,
        &crypto::decode_b64(&c.nonce)?,
        &crypto::decode_b64(&c.ciphertext)?,
    )?;
    let body: CommentBody =
        serde_json::from_slice(&plain).map_err(|e| Error::Protocol(format!("comment: {e}")))?;
    let created = body.created_at;
    Ok(Comment {
        comment_id: c.comment_id.clone(),
        revision: c.revision,
        author: body.author.trim().to_owned(),
        page: body.page.max(1),
        x: unit(body.x),
        y: unit(body.y),
        quote: body
            .quote
            .map(|q| q.trim().to_owned())
            .filter(|q| !q.is_empty()),
        body: body.body.trim().chars().take(MAX_BODY_CHARS).collect(),
        // Browsers send milliseconds; a value that small is seconds.
        created_ms: if created > 0.0 && created < 100_000_000_000.0 {
            created * 1000.0
        } else {
            finite(created).max(0.0)
        },
    })
}

fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// A page fraction: anything outside the page (a reviewer's browser can send it) is pulled to its edge.
fn unit(v: f64) -> f64 {
    finite(v).clamp(0.0, 1.0)
}

/// Decrypts what the relay returned, dropping what does not decrypt or has no text.
pub fn decrypt_all(key: &Key, items: &[EncryptedComment]) -> Decrypted {
    let mut out = Decrypted::default();
    for item in items {
        match decrypt_comment(key, item) {
            Ok(c) if !c.body.is_empty() && !c.comment_id.is_empty() => out.comments.push(c),
            _ => out.rejected += 1,
        }
    }
    out
}

/// What is new: comments whose `comment_id` was not imported before, once each (the first copy
/// wins when the relay repeats one), oldest first.
pub fn dedupe(comments: Vec<Comment>, already: &HashSet<String>) -> Vec<Comment> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut fresh: Vec<Comment> = comments
        .into_iter()
        .filter(|c| !already.contains(&c.comment_id) && taken.insert(c.comment_id.clone()))
        .collect();
    fresh.sort_by(|a, b| {
        a.created_ms
            .total_cmp(&b.created_ms)
            .then_with(|| a.comment_id.cmp(&b.comment_id))
    });
    fresh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> CommentBody {
        CommentBody {
            author: " Dr. Meier ".into(),
            page: 3,
            x: 0.25,
            y: 0.5,
            quote: Some("the proof is trivial".into()),
            body: text.into(),
            created_at: 1_760_000_000_000.0,
        }
    }

    fn comment(id: &str, at: f64) -> Comment {
        Comment {
            comment_id: id.into(),
            revision: 1,
            author: String::new(),
            page: 1,
            x: 0.0,
            y: 0.0,
            quote: None,
            body: format!("body {id}"),
            created_ms: at,
        }
    }

    #[test]
    fn a_comment_round_trips_through_the_relays_ciphertext() {
        let key = Key::random().unwrap();
        let enc = encrypt_comment(&key, "c-1", 2, &body("  Please cite Euler.  ")).unwrap();
        // Nothing readable is left in what the relay stores.
        let wire = serde_json::to_string(&enc).unwrap();
        assert!(!wire.contains("Euler") && !wire.contains("Meier"));
        let c = decrypt_comment(&key, &enc).unwrap();
        assert_eq!(c.comment_id, "c-1");
        assert_eq!(c.revision, 2);
        assert_eq!(c.author, "Dr. Meier");
        assert_eq!((c.page, c.x, c.y), (3, 0.25, 0.5));
        assert_eq!(c.quote.as_deref(), Some("the proof is trivial"));
        assert_eq!(c.body, "Please cite Euler.");
        assert_eq!(c.created_ms, 1_760_000_000_000.0);
    }

    #[test]
    fn a_comment_is_placed_on_the_page_by_fractions_of_its_size() {
        let key = Key::random().unwrap();
        let mut b = body("here");
        (b.x, b.y) = (0.5, 0.25);
        let c = decrypt_comment(&key, &encrypt_comment(&key, "a", 1, &b).unwrap()).unwrap();
        // A4 in points: half the width, a quarter of the height.
        assert_eq!(c.point_on(Some((595.0, 842.0))), Some((297.5, 210.5)));
        // US Letter: the same fractions, another page, another point.
        assert_eq!(c.point_on(Some((612.0, 792.0))), Some((306.0, 198.0)));
        // Without a page size there is no point to look up.
        assert_eq!(c.point_on(None), None);
        assert_eq!(c.point_on(Some((0.0, 842.0))), None);
        assert_eq!(c.point_on(Some((f64::NAN, 842.0))), None);
    }

    #[test]
    fn positions_outside_the_page_are_pulled_to_its_edge() {
        let key = Key::random().unwrap();
        let mut b = body("x");
        (b.x, b.y) = (-0.5, 7.0);
        let c = decrypt_comment(&key, &encrypt_comment(&key, "a", 1, &b).unwrap()).unwrap();
        assert_eq!((c.x, c.y), (0.0, 1.0));
    }

    /// The relay lists `seq` and `created_at` next to the ciphertext; both are read and neither
    /// matters for decrypting.
    #[test]
    fn what_the_live_relay_lists_parses() {
        let key = Key::random().unwrap();
        let enc = encrypt_comment(&key, "c-9", 3, &body("note")).unwrap();
        let json = serde_json::json!({
            "seq": 7, "comment_id": "c-9", "revision": 3, "nonce": enc.nonce,
            "ciphertext": enc.ciphertext, "created_at": 1_800_000_000, "unknown_future_field": true
        });
        let parsed: EncryptedComment = serde_json::from_value(json).unwrap();
        assert_eq!(
            (parsed.seq, parsed.created_at),
            (Some(7), Some(1_800_000_000))
        );
        assert_eq!(decrypt_comment(&key, &parsed).unwrap().body, "note");
    }

    #[test]
    fn a_password_protected_comment_needs_the_derived_key() {
        let k = Key::random().unwrap();
        let salt = crypto::random_salt().unwrap();
        let eff = crypto::effective_key(&k, Some(("pw", &salt)));
        let enc = encrypt_comment(&eff, "c", 1, &body("hello")).unwrap();
        assert!(decrypt_comment(&eff, &enc).is_ok());
        assert!(decrypt_comment(&k, &enc).is_err());
    }

    #[test]
    fn comments_that_do_not_decrypt_are_counted_and_dropped() {
        let key = Key::random().unwrap();
        let good = encrypt_comment(&key, "good", 1, &body("fine")).unwrap();
        let spam = encrypt_comment(&Key::random().unwrap(), "spam", 1, &body("buy now")).unwrap();
        let mut garbled = good.clone();
        garbled.comment_id = "garbled".into();
        garbled.ciphertext = "AAAA".into();
        let empty = encrypt_comment(&key, "empty", 1, &body("   ")).unwrap();
        let out = decrypt_all(&key, &[good, spam, garbled, empty]);
        assert_eq!(out.comments.len(), 1);
        assert_eq!(out.comments[0].comment_id, "good");
        assert_eq!(out.rejected, 3);
    }

    #[test]
    fn seconds_and_odd_numbers_in_created_at_are_made_sane() {
        let key = Key::random().unwrap();
        let mut b = body("x");
        b.created_at = 1_760_000_000.0;
        let c = decrypt_comment(&key, &encrypt_comment(&key, "a", 1, &b).unwrap()).unwrap();
        assert_eq!(c.created_ms, 1_760_000_000_000.0);
        b.created_at = 0.0;
        b.page = 0;
        let c = decrypt_comment(&key, &encrypt_comment(&key, "b", 1, &b).unwrap()).unwrap();
        assert_eq!((c.created_ms, c.page), (0.0, 1));
    }

    #[test]
    fn dedupe_drops_comments_already_imported_and_repeats_within_a_batch() {
        let already: HashSet<String> = ["old".to_owned()].into();
        let batch = vec![
            comment("old", 1.0),
            comment("b", 30.0),
            comment("a", 20.0),
            comment("b", 31.0),
            comment("c", 10.0),
        ];
        let fresh = dedupe(batch, &already);
        let ids: Vec<&str> = fresh.iter().map(|c| c.comment_id.as_str()).collect();
        assert_eq!(ids, ["c", "a", "b"], "oldest first, each id once");
        assert_eq!(
            fresh[2].created_ms, 30.0,
            "the first copy of a repeated id wins"
        );
    }

    #[test]
    fn syncing_twice_adds_nothing_the_second_time() {
        let mut imported: HashSet<String> = HashSet::new();
        let batch = vec![comment("a", 1.0), comment("b", 2.0)];
        let first = dedupe(batch.clone(), &imported);
        imported.extend(first.iter().map(|c| c.comment_id.clone()));
        assert_eq!(first.len(), 2);
        assert!(dedupe(batch, &imported).is_empty());
    }
}
