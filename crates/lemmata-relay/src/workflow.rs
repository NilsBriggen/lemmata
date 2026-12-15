//! The steps of Share for Review, from a PDF to a record, without any interface: create a share,
//! update it in place, pull the reviewers' comments, revoke it. The app calls these and shows
//! the result; the tests here run them against a stand-in relay.

use crate::Error;
use crate::client::{Client, ShareUpload};
use crate::comments::{self, Comment};
use crate::crypto::{self, Key, SALT_LEN};
use crate::share::{Expiry, ShareRecord};
use std::collections::HashSet;

/// Comment pages fetched in one sync at most (the relay keeps up to 500 comments per share).
const MAX_PAGES: usize = 20;

/// A share before it exists on the relay: its keys and the ciphertext.
pub struct NewShare {
    /// `K`, which goes into the link.
    pub key: Key,
    /// What encrypts: `K` itself, or `K` mixed with the password.
    pub effective: Key,
    pub upload: ShareUpload,
}

/// Encrypts the PDF under a new random key (and the password, when one is given). This is the
/// slow step with a password (600 000 PBKDF2 rounds): run it off the interface thread.
pub fn encrypt_new(pdf: &[u8], password: Option<&str>, expiry: Expiry) -> Result<NewShare, Error> {
    let key = Key::random()?;
    let password = password.filter(|p| !p.is_empty());
    let salt: Option<[u8; SALT_LEN]> = password.map(|_| crypto::random_salt()).transpose()?;
    let effective = match (password, &salt) {
        (Some(p), Some(s)) => crypto::effective_key(&key, Some((p, s.as_slice()))),
        _ => key.clone(),
    };
    let sealed = crypto::seal(&effective, pdf)?;
    Ok(NewShare {
        key,
        effective,
        upload: ShareUpload {
            ciphertext: sealed.ciphertext,
            nonce: sealed.nonce,
            ttl_days: expiry.days(),
            password_salt: salt.map(|s| crypto::encode_b64(&s)),
        },
    })
}

/// Uploads a new share and returns what the project keeps of it.
pub async fn upload_new(
    client: &Client,
    relay_url: &str,
    new: NewShare,
    expiry: Expiry,
) -> Result<ShareRecord, Error> {
    let salt = new.upload.password_salt.clone();
    let created = client.create_share(new.upload).await?;
    Ok(ShareRecord {
        share_id: created.share_id,
        key: new.key.to_base64url(),
        owner_token: created.owner_token,
        revision: created.revision,
        expires_at: created.expires_at,
        ttl_days: expiry.days(),
        relay_url: relay_url.to_owned(),
        effective_key: salt.is_some().then(|| new.effective.to_base64url()),
        password_salt: salt,
        comment_cursor: None,
        imported: Vec::new(),
    })
}

/// Encrypts a newer PDF for an existing share: the same key (and password salt), so the link
/// stays as it is, and a fresh nonce.
pub fn encrypt_update(record: &ShareRecord, pdf: &[u8]) -> Result<ShareUpload, Error> {
    let sealed = crypto::seal(&record.encryption_key()?, pdf)?;
    Ok(ShareUpload {
        ciphertext: sealed.ciphertext,
        nonce: sealed.nonce,
        ttl_days: record.ttl_days,
        password_salt: record.password_salt.clone(),
    })
}

/// `PUT`s the new copy: the same link, the next revision, the expiry timer reset.
pub async fn upload_update(
    client: &Client,
    record: &ShareRecord,
    upload: ShareUpload,
) -> Result<ShareRecord, Error> {
    let updated = client
        .update_share(&record.share_id, &record.owner_token, upload)
        .await?;
    Ok(ShareRecord {
        revision: updated.revision,
        expires_at: updated.expires_at,
        ..record.clone()
    })
}

/// What a sync found.
#[derive(Debug, Default, PartialEq)]
pub struct Pulled {
    /// Decrypted comments not imported before, oldest first.
    pub fresh: Vec<Comment>,
    /// Comments that did not decrypt and were left out.
    pub rejected: usize,
    /// Where the next sync starts.
    pub cursor: Option<String>,
}

/// Fetches and decrypts the comments after the record's cursor, locally.
pub async fn pull_comments(client: &Client, record: &ShareRecord) -> Result<Pulled, Error> {
    let key = record.encryption_key()?;
    let already: HashSet<String> = record.imported.iter().cloned().collect();
    let mut cursor = record.comment_cursor.clone();
    let (mut all, mut rejected) = (Vec::new(), 0);
    for _ in 0..MAX_PAGES {
        let page = client
            .fetch_comments(&record.share_id, cursor.as_deref())
            .await?;
        let empty = page.comments.is_empty();
        let done = comments::decrypt_all(&key, &page.comments);
        all.extend(done.comments);
        rejected += done.rejected;
        let next = page.cursor.or_else(|| cursor.clone());
        let moved = next != cursor;
        cursor = next;
        if empty || !moved {
            break;
        }
    }
    Ok(Pulled {
        fresh: comments::dedupe(all, &already),
        rejected,
        cursor,
    })
}

/// The record after the comments of `pulled` were imported.
pub fn after_import(record: &ShareRecord, pulled: &Pulled) -> ShareRecord {
    let mut next = record.clone();
    next.imported
        .extend(pulled.fresh.iter().map(|c| c.comment_id.clone()));
    next.comment_cursor = pulled.cursor.clone();
    next
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{relay, rt};
    use crate::comments::{CommentBody, encrypt_comment};
    use crate::share::{DEFAULT_RELAY_URL, parse_share_url};

    const PDF: &[u8] = b"%PDF-1.7 first draft";

    fn created_json() -> String {
        r#"{"share_id":"Sh4re","owner_token":"owner-tok","revision":1,"expires_at":1800000000,"ttl_days":14}"#
            .into()
    }

    #[test]
    fn creating_a_share_gives_a_record_whose_link_opens_what_was_uploaded() {
        rt().block_on(async {
            let (url, log) = relay(vec![(201, created_json())]).await;
            let new = encrypt_new(PDF, None, Expiry::Fortnight).unwrap();
            let rec = upload_new(&Client::without_proxy(&url), &url, new, Expiry::Fortnight)
                .await
                .unwrap();
            assert_eq!(
                (rec.share_id.as_str(), rec.revision, rec.ttl_days),
                ("Sh4re", 1, 14)
            );
            assert_eq!(rec.owner_token, "owner-tok");
            assert!(!rec.has_password() && rec.effective_key.is_none());
            // The link carries the key: a reviewer decrypts what the relay was sent with it.
            let (_, id, key) = parse_share_url(&rec.link().unwrap()).unwrap();
            assert_eq!(id, "Sh4re");
            let req = log.lock().unwrap()[0].clone();
            let nonce = crypto::decode_b64(req.header("x-nonce").unwrap()).unwrap();
            assert_eq!(crypto::open(&key, &nonce, &req.body).unwrap(), PDF);
        });
    }

    #[test]
    fn a_password_share_needs_both_the_link_and_the_password() {
        let new = encrypt_new(PDF, Some("hunter2"), Expiry::Week).unwrap();
        let salt = crypto::decode_b64(new.upload.password_salt.as_deref().unwrap()).unwrap();
        assert_eq!(new.upload.ttl_days, 7);
        let open_with = |key: &Key| crypto::open(key, &new.upload.nonce, &new.upload.ciphertext);
        assert!(open_with(&new.key).is_err(), "the link alone is not enough");
        let reviewer = crypto::effective_key(&new.key, Some(("hunter2", &salt)));
        assert_eq!(open_with(&reviewer).unwrap(), PDF);
        let wrong = crypto::effective_key(&new.key, Some(("hunter3", &salt)));
        assert!(open_with(&wrong).is_err());
        // An empty password is no password.
        assert!(
            encrypt_new(PDF, Some(""), Expiry::Day)
                .unwrap()
                .upload
                .password_salt
                .is_none()
        );
    }

    #[test]
    fn a_password_share_keeps_the_derived_key_but_never_the_password() {
        rt().block_on(async {
            let (url, _) = relay(vec![(201, created_json())]).await;
            let new = encrypt_new(PDF, Some("hunter2"), Expiry::Month).unwrap();
            let rec = upload_new(&Client::without_proxy(&url), &url, new, Expiry::Month)
                .await
                .unwrap();
            assert!(rec.has_password());
            assert_ne!(rec.effective_key.as_deref(), Some(rec.key.as_str()));
            let saved = serde_json::to_string(&rec).unwrap();
            assert!(!saved.contains("hunter2"));
            assert_eq!(rec.ttl_days, 30);
        });
    }

    #[test]
    fn updating_re_encrypts_under_the_same_key_so_the_link_does_not_change() {
        rt().block_on(async {
            let (url, log) = relay(vec![
                (201, created_json()),
                (
                    200,
                    r#"{"share_id":"Sh4re","revision":2,"expires_at":1801000000,"ttl_days":14}"#
                        .into(),
                ),
            ])
            .await;
            let client = Client::without_proxy(&url);
            let new = encrypt_new(PDF, Some("pw"), Expiry::Fortnight).unwrap();
            let rec = upload_new(&client, &url, new, Expiry::Fortnight)
                .await
                .unwrap();
            let link_before = rec.link().unwrap();

            let upload = encrypt_update(&rec, b"%PDF-1.7 second draft").unwrap();
            let next = upload_update(&client, &rec, upload).await.unwrap();
            assert_eq!(next.link().unwrap(), link_before, "same link");
            assert_eq!((next.revision, next.expires_at), (2, 1_801_000_000));
            assert_eq!(next.owner_token, rec.owner_token);
            assert_eq!(next.effective_key, rec.effective_key);

            let log = log.lock().unwrap();
            let (first, second) = (&log[0], &log[1]);
            assert_eq!(second.method, "PUT");
            assert_eq!(second.target, "/api/v1/shares/Sh4re");
            assert_eq!(second.header("authorization"), Some("Bearer owner-tok"));
            assert_eq!(
                second.header("x-ttl-days"),
                Some("14"),
                "the timer restarts"
            );
            assert_eq!(
                second.header("x-password-salt"),
                first.header("x-password-salt")
            );
            // A new nonce, a different ciphertext, the same key.
            let n2 = crypto::decode_b64(second.header("x-nonce").unwrap()).unwrap();
            let n1 = crypto::decode_b64(first.header("x-nonce").unwrap()).unwrap();
            assert_ne!(n1, n2);
            let eff = rec.encryption_key().unwrap();
            assert_eq!(
                crypto::open(&eff, &n2, &second.body).unwrap(),
                b"%PDF-1.7 second draft"
            );
        });
    }

    fn comment(key: &Key, id: &str, rev: u32, body: &str, at: f64) -> crate::EncryptedComment {
        encrypt_comment(
            key,
            id,
            rev,
            &CommentBody {
                author: "Reviewer".into(),
                page: 1,
                x: 0.1,
                y: 0.2,
                quote: None,
                body: body.into(),
                created_at: at,
            },
        )
        .unwrap()
    }

    fn record(key: &Key) -> ShareRecord {
        ShareRecord {
            share_id: "Sh4re".into(),
            key: key.to_base64url(),
            owner_token: "owner-tok".into(),
            revision: 2,
            expires_at: 1_800_000_000,
            ttl_days: 14,
            relay_url: DEFAULT_RELAY_URL.into(),
            password_salt: None,
            effective_key: None,
            comment_cursor: None,
            imported: vec![],
        }
    }

    #[test]
    fn syncing_imports_new_comments_once_and_resumes_after_the_cursor() {
        rt().block_on(async {
            let key = Key::random().unwrap();
            let a = comment(&key, "a", 1, "first", 1_000.0);
            let b = comment(&key, "b", 2, "second", 2_000.0);
            let spam = comment(&Key::random().unwrap(), "x", 1, "spam", 3_000.0);
            let page1 =
                serde_json::json!({ "comments": [b, a, spam], "next_cursor": 3 }).to_string();
            let page2 = serde_json::json!({ "comments": [], "next_cursor": 3 }).to_string();
            let c = comment(&key, "c", 2, "third", 4_000.0);
            let page3 = serde_json::json!({ "comments": [c, a], "next_cursor": 5 }).to_string();
            let page4 = serde_json::json!({ "comments": [], "next_cursor": 5 }).to_string();
            let (url, log) =
                relay(vec![(200, page1), (200, page2), (200, page3), (200, page4)]).await;
            let client = Client::without_proxy(&url);

            let mut rec = record(&key);
            let first = pull_comments(&client, &rec).await.unwrap();
            let bodies: Vec<&str> = first.fresh.iter().map(|c| c.body.as_str()).collect();
            assert_eq!(
                bodies,
                ["first", "second"],
                "oldest first, decrypted locally"
            );
            assert_eq!(
                first.rejected, 1,
                "the comment posted without the key is dropped"
            );
            assert_eq!(first.cursor.as_deref(), Some("3"));
            rec = after_import(&rec, &first);
            assert_eq!(rec.imported, ["a", "b"]);
            assert_eq!(
                rec.status(1_800_000_000),
                "Revision 2 · Expired · 2 comments"
            );

            // The next sync asks since the cursor and imports only what is new: "a" came again.
            let second = pull_comments(&client, &rec).await.unwrap();
            let bodies: Vec<&str> = second.fresh.iter().map(|c| c.body.as_str()).collect();
            assert_eq!(bodies, ["third"]);
            let log = log.lock().unwrap();
            assert_eq!(log[0].target, "/api/v1/shares/Sh4re/comments");
            assert_eq!(log[2].target, "/api/v1/shares/Sh4re/comments?since=3");
        });
    }

    #[test]
    fn a_relay_that_ignores_the_cursor_cannot_loop_the_sync_forever() {
        rt().block_on(async {
            let key = Key::random().unwrap();
            let page =
                serde_json::json!({ "comments": [comment(&key, "a", 1, "hi", 1.0)] }).to_string();
            let (url, log) = relay(vec![(200, page.clone()), (200, page)]).await;
            let pulled = pull_comments(&Client::without_proxy(&url), &record(&key))
                .await
                .unwrap();
            assert_eq!(pulled.fresh.len(), 1);
            assert_eq!(
                log.lock().unwrap().len(),
                1,
                "no cursor, so one page and done"
            );
        });
    }

    #[test]
    fn a_revoked_share_is_gone_for_good() {
        rt().block_on(async {
            let (url, log) = relay(vec![(204, String::new())]).await;
            Client::without_proxy(&url)
                .delete_share("Sh4re", "owner-tok")
                .await
                .unwrap();
            let log = log.lock().unwrap();
            assert_eq!(
                (log[0].method.as_str(), log[0].target.as_str()),
                ("DELETE", "/api/v1/shares/Sh4re")
            );
        });
    }
}
