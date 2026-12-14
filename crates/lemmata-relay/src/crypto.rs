//! The end-to-end encryption of Share for Review.
//!
//! Everything the relay stores is AES-256-GCM ciphertext. The 256-bit key `K` is made here, on
//! the author's machine, and travels only in the `#k=…` fragment of the share link, which a
//! browser never sends to a server. The relay therefore cannot read the PDF or the comments.
//!
//! With a reviewer password the key that encrypts is
//! `K_eff = HKDF-SHA256(ikm = K, salt = PBKDF2-HMAC-SHA256(NFC(password), share salt, 600 000), info = HKDF_INFO)`,
//! built from primitives WebCrypto has (`PBKDF2` → `HKDF`), so the browser viewer needs no plugin.
//! Only `K` and the salt are kept (never the password): `K_eff` is derived once, when the share
//! is created, and kept beside them so later updates and comment syncs need no password prompt.
//!
//! Binary values in JSON, headers and URLs are base64url without padding.

use crate::Error;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, Salt};
use ring::pbkdf2::{PBKDF2_HMAC_SHA256, derive};
use ring::rand::{SecureRandom, SystemRandom};
use std::num::NonZeroU32;
use unicode_normalization::UnicodeNormalization as _;

/// Bytes of an AES-256 key.
pub const KEY_LEN: usize = 32;
/// Bytes of the random salt stored in the share's metadata when a password is set.
pub const SALT_LEN: usize = 16;
/// PBKDF2 rounds; WebCrypto in a current browser does this in well under a second.
pub const PBKDF2_ROUNDS: u32 = 600_000;
/// HKDF's `info`, which the relay's browser viewer uses too (`docs/CRYPTO.md` in lemmata-relay).
pub const HKDF_INFO: &[u8] = b"lemmata-relay/v1/share-key";

/// 256 random bits: the share's key `K`, or the effective key derived from it.
#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; KEY_LEN]);

impl std::fmt::Debug for Key {
    /// A key never lands in a log by accident.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

impl Key {
    pub fn random() -> Result<Self, Error> {
        let mut bytes = [0_u8; KEY_LEN];
        fill_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }

    /// The text used in the link fragment and in saved share records.
    pub fn to_base64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    pub fn from_base64url(text: &str) -> Result<Self, Error> {
        let bytes = decode_b64(text.trim())?;
        let bytes: [u8; KEY_LEN] = bytes
            .try_into()
            .map_err(|_| Error::Crypto("the key is not 256 bits long".into()))?;
        Ok(Self(bytes))
    }
}

pub fn fill_random(out: &mut [u8]) -> Result<(), Error> {
    SystemRandom::new()
        .fill(out)
        .map_err(|_| Error::Crypto("the system has no secure random numbers".into()))
}

pub fn random_salt() -> Result<[u8; SALT_LEN], Error> {
    let mut salt = [0_u8; SALT_LEN];
    fill_random(&mut salt)?;
    Ok(salt)
}

pub fn encode_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode_b64(text: &str) -> Result<Vec<u8>, Error> {
    // Be liberal in what is read: a padded or standard-alphabet value is still the same bytes.
    let text = text
        .trim()
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| Error::Crypto("not valid base64url".into()))
}

/// The key that encrypts: `K` itself without a password, else the HKDF of `K` and the stretched
/// password (see the module docs).
pub fn effective_key(key: &Key, password: Option<(&str, &[u8])>) -> Key {
    effective_key_with_rounds(key, password, PBKDF2_ROUNDS)
}

fn effective_key_with_rounds(key: &Key, password: Option<(&str, &[u8])>, rounds: u32) -> Key {
    let Some((password, salt)) = password.filter(|(p, _)| !p.is_empty()) else {
        return key.clone();
    };
    let mut stretched = [0_u8; KEY_LEN];
    derive(
        PBKDF2_HMAC_SHA256,
        NonZeroU32::new(rounds).unwrap_or(NonZeroU32::MIN),
        salt,
        password.nfc().collect::<String>().as_bytes(),
        &mut stretched,
    );
    let mut out = [0_u8; KEY_LEN];
    Salt::new(HKDF_SHA256, &stretched)
        .extract(key.as_bytes())
        .expand(&[HKDF_INFO], HKDF_SHA256)
        .and_then(|okm| okm.fill(&mut out))
        .expect("HKDF-SHA256 can always produce 32 bytes");
    Key(out)
}

/// What one encryption produced: the 96-bit nonce and the ciphertext with its 16-byte tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    pub nonce: [u8; NONCE_LEN],
    pub ciphertext: Vec<u8>,
}

/// Encrypts with a fresh random nonce. A key is used for many messages (every update and every
/// comment), so the nonce is never reused: 96 random bits are plenty for that count.
pub fn seal(key: &Key, plaintext: &[u8]) -> Result<Sealed, Error> {
    let mut nonce = [0_u8; NONCE_LEN];
    fill_random(&mut nonce)?;
    Ok(Sealed {
        ciphertext: seal_with_nonce(key, &nonce, plaintext)?,
        nonce,
    })
}

fn seal_with_nonce(key: &Key, nonce: &[u8; NONCE_LEN], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    let mut buf = plaintext.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::empty(), &mut buf)
        .map_err(|_| Error::Crypto("encryption failed".into()))?;
    Ok(buf)
}

/// Decrypts and checks the tag: a wrong key, a wrong password or changed bytes all fail alike.
pub fn open(key: &Key, nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
    let nonce: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| Error::Crypto("the nonce is not 96 bits long".into()))?;
    let mut buf = ciphertext.to_vec();
    let plain = cipher(key)?
        .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
        .map_err(|_| {
            Error::Crypto("could not decrypt (wrong key or password, or damaged data)".into())
        })?;
    Ok(plain.to_vec())
}

fn cipher(key: &Key) -> Result<LessSafeKey, Error> {
    UnboundKey::new(&AES_256_GCM, key.as_bytes())
        .map(LessSafeKey::new)
        .map_err(|_| Error::Crypto("the key is unusable".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2 000 rounds keep the tests quick; the default count is checked once below.
    const FEW: u32 = 2_000;

    #[test]
    fn a_pdf_round_trips_without_a_password() {
        let key = Key::random().unwrap();
        let pdf = b"%PDF-1.7\n... not really a pdf ...\n%%EOF".to_vec();
        let sealed = seal(&key, &pdf).unwrap();
        assert_eq!(
            sealed.ciphertext.len(),
            pdf.len() + 16,
            "plaintext plus the GCM tag"
        );
        assert_ne!(&sealed.ciphertext[..pdf.len()], pdf.as_slice());
        assert_eq!(open(&key, &sealed.nonce, &sealed.ciphertext).unwrap(), pdf);
    }

    #[test]
    fn a_pdf_round_trips_with_a_password() {
        let key = Key::random().unwrap();
        let salt = random_salt().unwrap();
        let eff = effective_key_with_rounds(&key, Some(("correct horse", &salt)), FEW);
        assert_ne!(eff, key, "a password changes the key that encrypts");
        let sealed = seal(&eff, b"secret thesis").unwrap();

        // The reviewer derives the same key from the link's K, the salt and the password.
        let again = effective_key_with_rounds(&key, Some(("correct horse", &salt)), FEW);
        assert_eq!(
            open(&again, &sealed.nonce, &sealed.ciphertext).unwrap(),
            b"secret thesis"
        );

        // Neither the bare link key nor a wrong password opens it.
        assert!(open(&key, &sealed.nonce, &sealed.ciphertext).is_err());
        let wrong = effective_key_with_rounds(&key, Some(("battery staple", &salt)), FEW);
        assert!(open(&wrong, &sealed.nonce, &sealed.ciphertext).is_err());
        // Nor does the right password with a different link key.
        let other =
            effective_key_with_rounds(&Key::random().unwrap(), Some(("correct horse", &salt)), FEW);
        assert!(open(&other, &sealed.nonce, &sealed.ciphertext).is_err());
    }

    /// Values made by lemmata-relay's independent `scripts/share_client.py` (`effective_key`,
    /// Python `cryptography`) from the same inputs. A round trip cannot catch a wrong HKDF
    /// `info` or PBKDF2 round count, because both sides of it would share the mistake: this can.
    #[test]
    fn the_password_key_matches_the_relays_reference_client() {
        let k = Key::from_bytes(std::array::from_fn(|i| i as u8));
        let salt: Vec<u8> = (100..116).collect();
        let hex =
            |key: &Key| -> String { key.as_bytes().iter().map(|b| format!("{b:02x}")).collect() };
        assert_eq!(
            hex(&effective_key(&k, Some(("correct horse", &salt)))),
            "e13eb53b04ab64df56a161e8d6f10a6e0ed470d5767074c1e357cafe2376a2df"
        );
        // "Zöé" typed as o + combining diaeresis and e + combining acute (NFD) is the same
        // password as the precomposed form: both are NFC-normalised first (values from Python's
        // unicodedata.normalize("NFC", …) fed to share_client.effective_key).
        let nfc = "2f60d8acee4d4ea0e912f2874673b6de37d2021a42bbfaefbba87b147bb32db0";
        for pw in ["Zo\u{308}e\u{301}", "Z\u{f6}\u{e9}", "Zo\u{308}\u{e9}"] {
            assert_eq!(hex(&effective_key(&k, Some((pw, &salt)))), nfc, "{pw:?}");
        }
        // Another password (mixed forms) differs, and agrees with the reference too.
        let mixed = "520b11b572d6494626d12da64a2872481c9ab94c07eb18122cede0471b2a073e";
        for pw in ["Zo\u{308}e\u{e9}", "Z\u{f6}e\u{e9}"] {
            assert_eq!(hex(&effective_key(&k, Some((pw, &salt)))), mixed, "{pw:?}");
        }
    }

    #[test]
    fn no_or_an_empty_password_leaves_the_key_alone() {
        let key = Key::random().unwrap();
        assert_eq!(effective_key(&key, None), key);
        assert_eq!(effective_key(&key, Some(("", &[1, 2, 3]))), key);
    }

    #[test]
    fn the_real_round_count_is_the_one_in_the_spec() {
        assert_eq!(PBKDF2_ROUNDS, 600_000);
        let key = Key::from_bytes([7; KEY_LEN]);
        let salt = [9_u8; SALT_LEN];
        let a = effective_key(&key, Some(("pw", &salt)));
        let b = effective_key(&key, Some(("pw", &salt)));
        assert_eq!(a, b, "derivation is deterministic");
        assert_ne!(a, effective_key_with_rounds(&key, Some(("pw", &salt)), FEW));
    }

    #[test]
    fn changed_ciphertext_nonce_or_key_is_rejected() {
        let key = Key::random().unwrap();
        let sealed = seal(&key, b"draft 1").unwrap();
        let mut bad = sealed.ciphertext.clone();
        bad[0] ^= 1;
        assert!(open(&key, &sealed.nonce, &bad).is_err());
        assert!(
            open(
                &key,
                &sealed.nonce,
                &sealed.ciphertext[..sealed.ciphertext.len() - 1]
            )
            .is_err()
        );
        let mut nonce = sealed.nonce;
        nonce[0] ^= 1;
        assert!(open(&key, &nonce, &sealed.ciphertext).is_err());
        assert!(open(&key, &sealed.nonce[..8], &sealed.ciphertext).is_err());
        assert!(open(&Key::random().unwrap(), &sealed.nonce, &sealed.ciphertext).is_err());
    }

    #[test]
    fn every_encryption_has_its_own_nonce() {
        let key = Key::random().unwrap();
        let a = seal(&key, b"same").unwrap();
        let b = seal(&key, b"same").unwrap();
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    /// NIST's AES-256-GCM test case 14 (key and IV of zeros, one zero block): a published
    /// vector, so a wrong cipher or a wrong tag layout cannot pass.
    #[test]
    fn aes_256_gcm_matches_a_published_vector() {
        let key = Key::from_bytes([0; KEY_LEN]);
        let out = seal_with_nonce(&key, &[0; NONCE_LEN], &[0; 16]).unwrap();
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919"
        );
    }

    #[test]
    fn keys_survive_the_text_form_and_reject_bad_text() {
        let key = Key::random().unwrap();
        let text = key.to_base64url();
        assert_eq!(text.len(), 43, "256 bits in unpadded base64url");
        assert!(!text.contains(['+', '/', '=']));
        assert_eq!(Key::from_base64url(&text).unwrap(), key);
        assert!(Key::from_base64url("too-short").is_err());
        assert!(Key::from_base64url("!!!").is_err());
        assert_eq!(format!("{key:?}"), "Key(…)");
    }
}
