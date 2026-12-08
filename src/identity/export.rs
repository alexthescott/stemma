//! A node's key files, wrapped with a passphrase so they can be kept off the drive (a password
//! manager, another disk). Inside is exactly what `node.key` and `node.pq.key` hold: the format
//! is docs/crypto.md, "Exporting the node key".

use super::{IdentityError, KEY_FILE, PQ_KEY_FILE};
use crate::model::{from_hex, to_hex as hex};
use aws_lc_rs::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use std::fs;
use std::io::Write;
use std::path::Path;

const MAGIC: &str = "stemma node key export v1";
const KDF: &str = "argon2id m=65536 t=3 p=1";
pub const MIN_PASSPHRASE: usize = 12;

fn derive(passphrase: &str, salt: &[u8]) -> Result<LessSafeKey, IdentityError> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let params = Params::new(65536, 3, 1, Some(32)).map_err(|e| bad(e.to_string()))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|e| bad(e.to_string()))?;
    let unbound = UnboundKey::new(&AES_256_GCM, &key).map_err(|_| bad("key setup".into()))?;
    Ok(LessSafeKey::new(unbound))
}

fn bad(why: String) -> IdentityError {
    IdentityError::BadKey(why)
}

fn header(salt: &str, nonce: &str) -> String {
    format!("{MAGIC}\n{KDF}\nsalt {salt}\nnonce {nonce}\n")
}

/// The export file's text for the key files in `root`.
pub fn export(root: &Path, passphrase: &str) -> Result<String, IdentityError> {
    if passphrase.chars().count() < MIN_PASSPHRASE {
        return Err(bad(format!(
            "the passphrase must be at least {MIN_PASSPHRASE} characters"
        )));
    }
    let mut plain = String::new();
    for file in [KEY_FILE, PQ_KEY_FILE] {
        let text = fs::read_to_string(root.join(file)).map_err(|e| bad(format!("{file}: {e}")))?;
        plain.push_str(&format!("{file} {}\n", text.trim()));
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut salt).map_err(|e| bad(e.to_string()))?;
    getrandom::fill(&mut nonce).map_err(|e| bad(e.to_string()))?;
    let head = header(&hex(&salt), &hex(&nonce));
    let mut body = plain.into_bytes();
    derive(passphrase, &salt)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(head.as_bytes()),
            &mut body,
        )
        .map_err(|_| bad("could not encrypt".into()))?;
    Ok(format!("{head}{}\n", hex(&body)))
}

/// Both seeds from an export, as the hex their files hold: `(node.key, node.pq.key)`.
pub fn open(text: &str, passphrase: &str) -> Result<(String, String), IdentityError> {
    let not_export = || bad("this is not a Stemma node key export".into());
    let mut lines = text.lines();
    let (magic, kdf) = (lines.next(), lines.next());
    if magic != Some(MAGIC) || kdf != Some(KDF) {
        return Err(not_export());
    }
    let field = |l: Option<&str>, name: &str| {
        l.and_then(|l| l.strip_prefix(name))
            .and_then(|v| v.strip_prefix(' '))
            .map(str::to_owned)
    };
    let salt = field(lines.next(), "salt").ok_or_else(not_export)?;
    let nonce_hex = field(lines.next(), "nonce").ok_or_else(not_export)?;
    let mut body = lines
        .next()
        .and_then(|l| from_hex(l.trim()))
        .ok_or_else(not_export)?;
    let nonce: [u8; NONCE_LEN] = from_hex(&nonce_hex)
        .and_then(|n| n.try_into().ok())
        .ok_or_else(not_export)?;
    let head = header(&salt, &nonce_hex);
    let plain = derive(passphrase, &from_hex(&salt).ok_or_else(not_export)?)?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(head.as_bytes()),
            &mut body,
        )
        .map_err(|_| bad("wrong passphrase, or the file was changed".into()))?;
    let plain = std::str::from_utf8(plain).map_err(|_| not_export())?;
    let seed = |file: &str| {
        plain
            .lines()
            .find_map(|l| l.strip_prefix(file)?.strip_prefix(' '))
            .filter(|s| s.len() == 64 && from_hex(s).is_some())
            .map(str::to_owned)
            .ok_or_else(not_export)
    };
    Ok((seed(KEY_FILE)?, seed(PQ_KEY_FILE)?))
}

/// What [`import`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Imported {
    Written,
    AlreadyThese,
}

/// Puts the exported keys in `root`. Never replaces a different key: that would make this store
/// a different node.
pub fn import(
    root: &Path,
    tmp: &Path,
    seeds: &(String, String),
) -> Result<Imported, IdentityError> {
    let pairs = [(KEY_FILE, &seeds.0), (PQ_KEY_FILE, &seeds.1)];
    let mut all_same = true;
    for (file, seed) in pairs {
        match fs::read_to_string(root.join(file)) {
            Ok(t) if t.trim() == seed.as_str() => {}
            Ok(_) => {
                return Err(bad(format!(
                    "{file} already holds a different key; this store is another node. Move it \
                     aside first if you are sure"
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => all_same = false,
            Err(e) => return Err(IdentityError::Io(e.to_string())),
        }
    }
    if all_same {
        return Ok(Imported::AlreadyThese);
    }
    fs::create_dir_all(tmp).map_err(|e| IdentityError::Io(e.to_string()))?;
    for (file, seed) in pairs {
        let path = root.join(file);
        if path.exists() {
            continue;
        }
        let staged = tmp.join(format!("{file}-{}", super::random_hex(6)));
        let write = || -> std::io::Result<()> {
            let mut f = crate::platform::private_file(&staged, true)?;
            f.write_all(seed.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
            fs::rename(&staged, &path)
        };
        write().map_err(|e| IdentityError::Io(e.to_string()))?;
    }
    Ok(Imported::Written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::NodeKey;

    const PASS: &str = "a long enough passphrase";

    #[test]
    fn an_export_brings_back_the_same_node() {
        let dir = tempfile::TempDir::new().unwrap();
        let (root, tmp) = (dir.path().join("a"), dir.path().join("tmp"));
        fs::create_dir_all(&root).unwrap();
        let id = NodeKey::load_or_create(&root, &tmp).unwrap().id();
        let text = export(&root, PASS).unwrap();
        assert!(!text.contains(
            &fs::read_to_string(root.join(KEY_FILE))
                .unwrap()
                .trim()
                .to_owned()
        ));

        assert!(open(&text, "not the passphrase!").is_err());
        let tampered = text.replace("m=65536", "m=8");
        assert!(open(&tampered, PASS).is_err());
        assert!(export(&root, "short").is_err());

        let seeds = open(&text, PASS).unwrap();
        let other = dir.path().join("b");
        fs::create_dir_all(&other).unwrap();
        assert_eq!(import(&other, &tmp, &seeds).unwrap(), Imported::Written);
        assert_eq!(NodeKey::load_or_create(&other, &tmp).unwrap().id(), id);
        assert_eq!(
            import(&other, &tmp, &seeds).unwrap(),
            Imported::AlreadyThese
        );
    }

    #[test]
    fn an_import_never_replaces_a_different_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let (a, b, tmp) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("t"),
        );
        for d in [&a, &b] {
            fs::create_dir_all(d).unwrap();
            NodeKey::load_or_create(d, &tmp).unwrap();
        }
        let before = fs::read_to_string(b.join(KEY_FILE)).unwrap();
        let seeds = open(&export(&a, PASS).unwrap(), PASS).unwrap();
        assert!(import(&b, &tmp, &seeds).is_err());
        assert_eq!(fs::read_to_string(b.join(KEY_FILE)).unwrap(), before);
    }
}
