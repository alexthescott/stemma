//! Signing in on one node with an account of another (pure: the caller passes the clock).
//!
//! 1. The node being visited (the *visitor* node, B) signs a [`Request`]: "someone at `back`
//!    wants to sign in here as one of `home`'s people", with a fresh nonce.
//! 2. The browser carries it to the home node (A), where the person signs in as usual. A checks
//!    the request came from a node it is paired with and is meant for A, and signs an
//!    [`Assertion`]: "account `user` (`name`) is signing in at B, for this nonce".
//! 3. The browser carries the assertion back to `back`; B checks A's signature, that A may vouch
//!    for people there, and that the nonce is the one it handed this browser.
//!
//! Both travel as opaque text in a URL fragment (never sent to a server by the browser) and then
//! in a POST body. Every field is part of what is signed, with the purpose and both nodes' keys,
//! so neither message can be replayed at another node or used as the other.

use super::{verify, IdentityError, NodeKey};
use crate::model::to_hex as hex;
use serde::{Deserialize, Serialize};

const REQUEST_PREFIX: &str = "stemma-signin-request-v1";
const ASSERTION_PREFIX: &str = "stemma-signin-v1";
/// The purpose of a request that pairs two nodes as one person's own (see `docs/sync-model.md`),
/// as opposed to signing a person in (no purpose).
pub const SAME_ACCOUNT: &str = "same-account";
/// How long the person has, from pressing "sign in with another node" to arriving back.
pub const SIGNIN_TTL_SECS: u64 = 600;
/// Longest text accepted for a message (it is hex in a URL; a real one is under 2 KB).
const MAX_TEXT: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The home node's public key: who is asked to vouch.
    pub home: String,
    /// The node signing the request, where the person wants to be signed in.
    pub visitor: String,
    /// Where the browser goes back to: the visitor node's address as the browser reached it.
    pub back: String,
    pub nonce: String,
    pub expires: u64,
    /// What the request is for: `None` signs the person in; [`SAME_ACCOUNT`] pairs the two nodes
    /// as one person's. It is part of what is signed, so one kind cannot be turned into the other.
    /// Absent from old messages, which encode exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub sig: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assertion {
    /// The node the person is signing in at.
    pub visitor: String,
    /// The node vouching (whose key signed this).
    pub home: String,
    /// The account's id on the home node: with `home`, the account's identity.
    pub user: i64,
    /// The account's name on the home node, a suggestion for the name at the visitor node.
    pub name: String,
    pub nonce: String,
    pub expires: u64,
    /// Copied from the request it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub sig: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SigninError {
    /// Not a message this version can read.
    Malformed,
    /// Meant for another node.
    WrongNode,
    Expired,
    BadSignature,
    /// A message made for something else (a pairing used to sign in, or the other way round).
    WrongPurpose,
}

impl std::fmt::Display for SigninError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "that sign-in link is not valid",
            Self::WrongNode => "that sign-in link is for another node",
            Self::Expired => "that sign-in link has expired; start again",
            Self::BadSignature => "that sign-in link was not signed by the node it names",
            Self::WrongPurpose => "that link was made for something else",
        })
    }
}

impl std::error::Error for SigninError {}

impl From<IdentityError> for SigninError {
    fn from(_: IdentityError) -> Self {
        Self::BadSignature
    }
}

/// No field may carry a line break: each is one line of what is signed.
fn one_line(parts: &[&str]) -> Result<(), SigninError> {
    if parts.iter().any(|p| p.contains(['\n', '\r'])) {
        return Err(SigninError::Malformed);
    }
    Ok(())
}

/// What is signed. A message with no purpose is exactly what it always was; one with a purpose
/// carries it as a last line, so the two can never share a signature.
fn request_text(r: &Request) -> String {
    let mut text = format!(
        "{REQUEST_PREFIX}\n{}\n{}\n{}\n{}\n{}",
        r.home, r.visitor, r.back, r.nonce, r.expires
    );
    if let Some(p) = &r.purpose {
        text.push('\n');
        text.push_str(p);
    }
    text
}

fn assertion_text(a: &Assertion) -> String {
    let mut text = format!(
        "{ASSERTION_PREFIX}\n{}\n{}\n{}\n{}\n{}\n{}",
        a.visitor, a.home, a.user, a.name, a.nonce, a.expires
    );
    if let Some(p) = &a.purpose {
        text.push('\n');
        text.push_str(p);
    }
    text
}

/// Turns a message into the opaque text the browser carries.
pub fn encode<T: Serialize>(m: &T) -> String {
    hex(&serde_json::to_vec(m).unwrap_or_default())
}

/// Reads text made by [`encode`]. Says nothing about whether it is genuine.
pub fn decode<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, SigninError> {
    if text.len() > MAX_TEXT || !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(SigninError::Malformed);
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|_| SigninError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| SigninError::Malformed)
}

/// The visitor node asks `home` to vouch for whoever is at `back`.
pub fn request(key: &NodeKey, home: &str, back: &str, nonce: &str, now: u64) -> Request {
    request_for(key, home, back, nonce, now, None)
}

/// Like [`request`], for a stated purpose (see [`SAME_ACCOUNT`]).
pub fn request_for(
    key: &NodeKey,
    home: &str,
    back: &str,
    nonce: &str,
    now: u64,
    purpose: Option<&str>,
) -> Request {
    let mut r = Request {
        home: home.to_owned(),
        visitor: key.public_hex(),
        back: back.to_owned(),
        nonce: nonce.to_owned(),
        expires: now + SIGNIN_TTL_SECS,
        purpose: purpose.map(str::to_owned),
        sig: String::new(),
    };
    r.sig = key.sign(request_text(&r).as_bytes());
    r
}

/// At the home node: is this a live request for `me`, signed by the node it names? (Whether that
/// node is one `me` is paired with is the caller's check.)
pub fn check_request(r: &Request, me: &str, now: u64) -> Result<(), SigninError> {
    one_line(&[&r.home, &r.visitor, &r.back, &r.nonce])?;
    one_line(&[r.purpose.as_deref().unwrap_or("")])?;
    if r.home != me {
        return Err(SigninError::WrongNode);
    }
    if now > r.expires || r.expires > now + SIGNIN_TTL_SECS + super::MAX_SKEW_SECS {
        return Err(SigninError::Expired);
    }
    verify(&r.visitor, request_text(r).as_bytes(), &r.sig)?;
    Ok(())
}

/// The home node vouches for account `user` (`name`), answering request `r`.
pub fn vouch(key: &NodeKey, r: &Request, user: i64, name: &str) -> Result<Assertion, SigninError> {
    one_line(&[name])?;
    let mut a = Assertion {
        visitor: r.visitor.clone(),
        home: key.public_hex(),
        user,
        name: name.to_owned(),
        nonce: r.nonce.clone(),
        expires: r.expires,
        purpose: r.purpose.clone(),
        sig: String::new(),
    };
    a.sig = key.sign(assertion_text(&a).as_bytes());
    Ok(a)
}

/// At the visitor node: is this a live assertion for `me`, signed by the node it names? (Whether
/// that node may vouch here, and whether the nonce is this browser's, are the caller's checks.)
pub fn check_assertion(a: &Assertion, me: &str, now: u64) -> Result<(), SigninError> {
    one_line(&[&a.visitor, &a.home, &a.name, &a.nonce])?;
    one_line(&[a.purpose.as_deref().unwrap_or("")])?;
    if a.visitor != me {
        return Err(SigninError::WrongNode);
    }
    if now > a.expires {
        return Err(SigninError::Expired);
    }
    verify(&a.home, assertion_text(a).as_bytes(), &a.sig)?;
    Ok(())
}

/// At the node that vouched: is this assertion one it signed itself (`me`), for the node that is
/// now showing it (`visitor`), still live? Used when the visiting node reports that the person
/// agreed, so a forged or stale assertion proves nothing.
pub fn check_issued(a: &Assertion, me: &str, visitor: &str, now: u64) -> Result<(), SigninError> {
    one_line(&[&a.visitor, &a.home, &a.name, &a.nonce])?;
    one_line(&[a.purpose.as_deref().unwrap_or("")])?;
    if a.home != me || a.visitor != visitor {
        return Err(SigninError::WrongNode);
    }
    if now > a.expires {
        return Err(SigninError::Expired);
    }
    verify(&a.home, assertion_text(a).as_bytes(), &a.sig)?;
    Ok(())
}

/// The purpose an assertion must have for the caller's use of it: `None` to sign a person in,
/// [`SAME_ACCOUNT`] to pair nodes.
pub fn expect_purpose(a: &Assertion, want: Option<&str>) -> Result<(), SigninError> {
    if a.purpose.as_deref() == want {
        Ok(())
    } else {
        Err(SigninError::WrongPurpose)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;

    #[test]
    fn a_request_and_its_answer_verify_only_where_they_are_meant_for() {
        let (a, b, c) = (
            NodeKey::generate(),
            NodeKey::generate(),
            NodeKey::generate(),
        );
        let r = request(&b, &a.public_hex(), "https://b.example", "n1", NOW);
        let r2: Request = decode(&encode(&r)).unwrap();
        assert_eq!(r2, r);
        check_request(&r, &a.public_hex(), NOW).unwrap();
        assert_eq!(
            check_request(&r, &c.public_hex(), NOW),
            Err(SigninError::WrongNode)
        );
        assert_eq!(
            check_request(&r, &a.public_hex(), NOW + SIGNIN_TTL_SECS + 1),
            Err(SigninError::Expired)
        );
        let mut moved = r.clone();
        moved.back = "https://evil.example".into();
        assert_eq!(
            check_request(&moved, &a.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );

        let ok = vouch(&a, &r, 7, "alex").unwrap();
        check_assertion(&ok, &b.public_hex(), NOW).unwrap();
        // Not usable at a third node, not after it expires, and no field can be changed.
        assert_eq!(
            check_assertion(&ok, &c.public_hex(), NOW),
            Err(SigninError::WrongNode)
        );
        assert_eq!(
            check_assertion(&ok, &b.public_hex(), r.expires + 1),
            Err(SigninError::Expired)
        );
        for change in [
            |a: &mut Assertion| a.user = 8,
            |a: &mut Assertion| a.name = "root".into(),
            |a: &mut Assertion| a.nonce = "n2".into(),
            |a: &mut Assertion| a.expires += 60,
        ] {
            let mut bad = ok.clone();
            change(&mut bad);
            assert_eq!(
                check_assertion(&bad, &b.public_hex(), NOW),
                Err(SigninError::BadSignature)
            );
        }
        // A node can't vouch in another node's name.
        let mut forged = vouch(&c, &r, 7, "alex").unwrap();
        forged.home = a.public_hex();
        assert_eq!(
            check_assertion(&forged, &b.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
    }

    #[test]
    fn line_breaks_and_junk_are_refused_not_signed() {
        let (a, b) = (NodeKey::generate(), NodeKey::generate());
        let r = request(&b, &a.public_hex(), "https://b.example", "n1", NOW);
        assert_eq!(
            vouch(&a, &r, 7, "alex\nroot").unwrap_err(),
            SigninError::Malformed
        );
        assert_eq!(decode::<Request>("zz").unwrap_err(), SigninError::Malformed);
        assert_eq!(
            decode::<Request>(&"ab".repeat(5000)).unwrap_err(),
            SigninError::Malformed
        );
        assert_eq!(
            decode::<Request>("7b7d").unwrap_err(),
            SigninError::Malformed
        );
    }

    #[test]
    fn a_message_without_a_purpose_is_byte_for_byte_what_it_always_was() {
        // Fixed fields, so a change to how plain sign-ins are signed fails here and not in the
        // field against a node that has not been upgraded.
        let r = Request {
            home: "aa".into(),
            visitor: "bb".into(),
            back: "https://b.example".into(),
            nonce: "n1".into(),
            expires: 1_700_000_600,
            purpose: None,
            sig: String::new(),
        };
        assert_eq!(
            request_text(&r),
            "stemma-signin-request-v1\naa\nbb\nhttps://b.example\nn1\n1700000600"
        );
        let a = Assertion {
            visitor: "bb".into(),
            home: "aa".into(),
            user: 7,
            name: "alex".into(),
            nonce: "n1".into(),
            expires: 1_700_000_600,
            purpose: None,
            sig: String::new(),
        };
        assert_eq!(
            assertion_text(&a),
            "stemma-signin-v1\nbb\naa\n7\nalex\nn1\n1700000600"
        );
        // And on the wire there is no new field, so an old node reads it as before.
        let wire = String::from_utf8(
            (0..encode(&r).len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&encode(&r)[i..i + 2], 16).unwrap())
                .collect(),
        )
        .unwrap();
        assert!(!wire.contains("purpose"), "{wire}");
        // A message from an old node, which has no such field, reads fine.
        let old = r#"{"home":"aa","visitor":"bb","back":"https://b.example","nonce":"n1","expires":1,"sig":"00"}"#;
        let r2: Request = decode(&hex(old.as_bytes())).unwrap();
        assert_eq!(r2.purpose, None);
    }

    #[test]
    fn a_pairing_request_cannot_pass_as_a_sign_in_or_the_other_way_round() {
        let (a, b) = (NodeKey::generate(), NodeKey::generate());
        let pair = request_for(
            &b,
            &a.public_hex(),
            "https://b.example",
            "n1",
            NOW,
            Some(SAME_ACCOUNT),
        );
        check_request(&pair, &a.public_hex(), NOW).unwrap();
        // Dropping the purpose breaks the signature, so it cannot be presented as a sign-in...
        let mut plain = pair.clone();
        plain.purpose = None;
        assert_eq!(
            check_request(&plain, &a.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        // ...and adding one to a sign-in request breaks it too.
        let mut sign_in = request(&b, &a.public_hex(), "https://b.example", "n2", NOW);
        sign_in.purpose = Some(SAME_ACCOUNT.into());
        assert_eq!(
            check_request(&sign_in, &a.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        // The answer carries the purpose, and a caller says which it expects.
        let ans = vouch(&a, &pair, 7, "alex").unwrap();
        check_assertion(&ans, &b.public_hex(), NOW).unwrap();
        expect_purpose(&ans, Some(SAME_ACCOUNT)).unwrap();
        assert_eq!(expect_purpose(&ans, None), Err(SigninError::WrongPurpose));
        let mut stripped = ans.clone();
        stripped.purpose = None;
        assert_eq!(
            check_assertion(&stripped, &b.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        let plain_ans = vouch(&a, &sign_in_request(&a, &b), 7, "alex").unwrap();
        assert_eq!(
            expect_purpose(&plain_ans, Some(SAME_ACCOUNT)),
            Err(SigninError::WrongPurpose)
        );
    }

    fn sign_in_request(a: &NodeKey, b: &NodeKey) -> Request {
        request(b, &a.public_hex(), "https://b.example", "n3", NOW)
    }
}
