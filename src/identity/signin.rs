//! Signing in on one node with an account of another (pure: the caller passes the clock).
//! Flow: docs/sync-model.md, "Signing in with another node". Every field is signed with the
//! purpose and both nodes' keys, so neither message replays at another node or passes as the other.

use super::{verify, IdentityError, NodeKey};
use crate::model::to_hex as hex;
use serde::{Deserialize, Serialize};

const REQUEST_PREFIX: &str = "stemma-signin-request-v1";
const ASSERTION_PREFIX: &str = "stemma-signin-v1";
/// The ML-DSA signatures sign the same fields under their own prefixes.
const REQUEST_PREFIX_PQ: &str = "stemma-signin-request-v2";
const ASSERTION_PREFIX_PQ: &str = "stemma-signin-v2";
/// Purpose of a request pairing two nodes as one person's own; signing in has no purpose.
pub const SAME_ACCOUNT: &str = "same-account";
/// Purpose of a request asking a person's own node to become the home of their account
/// (docs/sync-model.md, "Moving an account's home").
pub const MOVE_HOME: &str = "move-home";
/// From pressing "sign in with another node" to arriving back.
pub const SIGNIN_TTL_SECS: u64 = 600;
/// A real message is under 2 KB of hex.
/// Room for an ML-DSA-87 signature (~9.3 KB hex, twice that once encoded). These travel in a
/// URL fragment, which never reaches a server or proxy.
const MAX_TEXT: usize = 32768;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub home: String,
    pub visitor: String,
    /// The visitor node's address as the browser reached it.
    pub back: String,
    pub nonce: String,
    pub expires: u64,
    /// `None` signs a person in; signed, so one kind cannot become the other. Omitted when
    /// `None`, so a plain message encodes byte for byte as on older nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub sig: String,
    /// The visitor's ML-DSA signature; absent from a node older than ML-DSA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig_pq: Option<String>,
}

/// An account's id on its home node: what nodes tell each other. Never an id of an account here
/// (`repo::UserId`), even when the numbers are equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HomeUser(i64);

impl HomeUser {
    pub fn new(id: i64) -> Self {
        Self(id)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl std::fmt::Display for HomeUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assertion {
    pub visitor: String,
    pub home: String,
    /// With `home`, the account's identity; never the name.
    pub user: HomeUser,
    /// Only a suggestion for the name at the visitor node.
    pub name: String,
    pub nonce: String,
    pub expires: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    pub sig: String,
    /// The home node's ML-DSA signature; absent from a node older than ML-DSA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig_pq: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SigninError {
    Malformed,
    WrongNode,
    Expired,
    BadSignature,
    WrongPurpose,
    /// The other node never bound an ML-DSA key, and nothing is accepted on Ed25519 alone.
    NotPostQuantum,
}

impl std::fmt::Display for SigninError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "that sign-in link is not valid",
            Self::WrongNode => "that sign-in link is for another node",
            Self::Expired => "that sign-in link has expired; start again",
            Self::BadSignature => "that sign-in link was not signed by the node it names",
            Self::WrongPurpose => "that link was made for something else",
            Self::NotPostQuantum => {
                "that node has no post-quantum (ML-DSA) key bound here; update it to this version"
            }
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

/// A purpose goes on a last line, so a message with and without one never share a signature.
fn request_text(r: &Request) -> String {
    request_text_as(REQUEST_PREFIX, r)
}

fn request_text_as(prefix: &str, r: &Request) -> String {
    let mut text = format!(
        "{prefix}\n{}\n{}\n{}\n{}\n{}",
        r.home, r.visitor, r.back, r.nonce, r.expires
    );
    if let Some(p) = &r.purpose {
        text.push('\n');
        text.push_str(p);
    }
    text
}

fn assertion_text(a: &Assertion) -> String {
    assertion_text_as(ASSERTION_PREFIX, a)
}

fn assertion_text_as(prefix: &str, a: &Assertion) -> String {
    let mut text = format!(
        "{prefix}\n{}\n{}\n{}\n{}\n{}\n{}",
        a.visitor, a.home, a.user, a.name, a.nonce, a.expires
    );
    if let Some(p) = &a.purpose {
        text.push('\n');
        text.push_str(p);
    }
    text
}

pub fn encode<T: Serialize>(m: &T) -> String {
    hex(&serde_json::to_vec(m).unwrap_or_default())
}

/// Says nothing about whether the message is genuine.
pub fn decode<T: for<'de> Deserialize<'de>>(text: &str) -> Result<T, SigninError> {
    if text.len() > MAX_TEXT {
        return Err(SigninError::Malformed);
    }
    let bytes = crate::model::from_hex(text).ok_or(SigninError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| SigninError::Malformed)
}

#[cfg(test)]
pub fn request(key: &NodeKey, home: &str, back: &str, nonce: &str, now: u64) -> Request {
    request_for(key, home, back, nonce, now, None)
}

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
        sig_pq: None,
    };
    r.sig = key.sign(request_text(&r).as_bytes());
    r.sig_pq = Some(key.sign_pq(request_text_as(REQUEST_PREFIX_PQ, &r).as_bytes()));
    r
}

/// The visitor's request must carry a good ML-DSA signature under its pinned key (`pq`; `None`,
/// never bound, is refused), so a forged Ed25519 signature cannot send an answer somewhere else.
pub fn check_request_pq(r: &Request, pq: Option<&str>) -> Result<(), SigninError> {
    check_pq(
        pq,
        r.sig_pq.as_deref(),
        &request_text_as(REQUEST_PREFIX_PQ, r),
    )
}

/// The same for an assertion and the home node's pinned key.
pub fn check_assertion_pq(a: &Assertion, pq: Option<&str>) -> Result<(), SigninError> {
    check_pq(
        pq,
        a.sig_pq.as_deref(),
        &assertion_text_as(ASSERTION_PREFIX_PQ, a),
    )
}

fn check_pq(pq: Option<&str>, sig: Option<&str>, text: &str) -> Result<(), SigninError> {
    let Some(key) = pq else {
        return Err(SigninError::NotPostQuantum);
    };
    verify(key, text.as_bytes(), sig.ok_or(SigninError::BadSignature)?)?;
    Ok(())
}

/// At the home node. The caller must still check that the visitor is a paired node.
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

pub fn vouch(
    key: &NodeKey,
    r: &Request,
    user: HomeUser,
    name: &str,
) -> Result<Assertion, SigninError> {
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
        sig_pq: None,
    };
    a.sig = key.sign(assertion_text(&a).as_bytes());
    a.sig_pq = Some(key.sign_pq(assertion_text_as(ASSERTION_PREFIX_PQ, &a).as_bytes()));
    Ok(a)
}

/// At the visitor node. The caller must still check that `home` may vouch here and that the
/// nonce is this browser's.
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

/// At the home node, when a visitor shows an assertion back: it proves the person agreed only
/// if `me` signed it, for `visitor`, and it is still live.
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

        let ok = vouch(&a, &r, HomeUser::new(7), "alex").unwrap();
        check_assertion(&ok, &b.public_hex(), NOW).unwrap();
        assert_eq!(
            check_assertion(&ok, &c.public_hex(), NOW),
            Err(SigninError::WrongNode)
        );
        assert_eq!(
            check_assertion(&ok, &b.public_hex(), r.expires + 1),
            Err(SigninError::Expired)
        );
        for change in [
            |a: &mut Assertion| a.user = HomeUser::new(8),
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
        let mut forged = vouch(&c, &r, HomeUser::new(7), "alex").unwrap();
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
            vouch(&a, &r, HomeUser::new(7), "alex\nroot").unwrap_err(),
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
    fn once_a_key_is_pinned_the_ml_dsa_signature_is_required_and_checked() {
        let (a, b) = (NodeKey::generate(), NodeKey::generate());
        let r = request(&b, &a.public_hex(), "https://b.example", "n1", NOW);
        assert!(
            encode(&r).len() <= MAX_TEXT,
            "fits the limit with both signatures"
        );
        assert_eq!(check_request_pq(&r, None), Err(SigninError::NotPostQuantum));
        check_request_pq(&r, Some(&b.pq_public())).unwrap();
        assert_eq!(
            check_request_pq(&r, Some(&a.pq_public())),
            Err(SigninError::BadSignature)
        );
        // A request without one (an older node, or Ed25519 forged alone) is refused.
        let old = Request {
            sig_pq: None,
            ..r.clone()
        };
        assert_eq!(
            check_request_pq(&old, Some(&b.pq_public())),
            Err(SigninError::BadSignature)
        );
        // Moving the answer elsewhere breaks the ML-DSA signature as well as the Ed25519 one.
        let moved = Request {
            back: "https://evil.example".into(),
            ..r.clone()
        };
        assert!(check_request_pq(&moved, Some(&b.pq_public())).is_err());

        let ok = vouch(&a, &r, HomeUser::new(7), "alex").unwrap();
        assert!(encode(&ok).len() <= MAX_TEXT);
        check_assertion_pq(&ok, Some(&a.pq_public())).unwrap();
        let renamed = Assertion {
            name: "root".into(),
            ..ok.clone()
        };
        assert!(check_assertion_pq(&renamed, Some(&a.pq_public())).is_err());
        let stripped = Assertion { sig_pq: None, ..ok };
        assert!(check_assertion_pq(&stripped, Some(&a.pq_public())).is_err());
    }

    #[test]
    fn a_message_without_a_purpose_is_byte_for_byte_what_it_always_was() {
        // Pinned text: a change to plain sign-ins must fail here, not against an older node.
        let r = Request {
            home: "aa".into(),
            visitor: "bb".into(),
            back: "https://b.example".into(),
            nonce: "n1".into(),
            expires: 1_700_000_600,
            purpose: None,
            sig: String::new(),
            sig_pq: None,
        };
        assert_eq!(
            request_text(&r),
            "stemma-signin-request-v1\naa\nbb\nhttps://b.example\nn1\n1700000600"
        );
        let a = Assertion {
            visitor: "bb".into(),
            home: "aa".into(),
            user: HomeUser::new(7),
            name: "alex".into(),
            nonce: "n1".into(),
            expires: 1_700_000_600,
            purpose: None,
            sig: String::new(),
            sig_pq: None,
        };
        assert_eq!(
            assertion_text(&a),
            "stemma-signin-v1\nbb\naa\n7\nalex\nn1\n1700000600"
        );
        let wire = String::from_utf8(
            (0..encode(&r).len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&encode(&r)[i..i + 2], 16).unwrap())
                .collect(),
        )
        .unwrap();
        assert!(!wire.contains("purpose"), "{wire}");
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
        let mut plain = pair.clone();
        plain.purpose = None;
        assert_eq!(
            check_request(&plain, &a.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        let mut sign_in = request(&b, &a.public_hex(), "https://b.example", "n2", NOW);
        sign_in.purpose = Some(SAME_ACCOUNT.into());
        assert_eq!(
            check_request(&sign_in, &a.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        let ans = vouch(&a, &pair, HomeUser::new(7), "alex").unwrap();
        check_assertion(&ans, &b.public_hex(), NOW).unwrap();
        expect_purpose(&ans, Some(SAME_ACCOUNT)).unwrap();
        assert_eq!(expect_purpose(&ans, None), Err(SigninError::WrongPurpose));
        let mut stripped = ans.clone();
        stripped.purpose = None;
        assert_eq!(
            check_assertion(&stripped, &b.public_hex(), NOW),
            Err(SigninError::BadSignature)
        );
        let plain_ans = vouch(&a, &sign_in_request(&a, &b), HomeUser::new(7), "alex").unwrap();
        assert_eq!(
            expect_purpose(&plain_ans, Some(SAME_ACCOUNT)),
            Err(SigninError::WrongPurpose)
        );
    }

    fn sign_in_request(a: &NodeKey, b: &NodeKey) -> Request {
        request(b, &a.public_hex(), "https://b.example", "n3", NOW)
    }
}
