use super::*;

fn entry(path: &str, size: u64, exec: bool, data: &[u8]) -> ManifestEntry {
    let h = Hash::of(data);
    ManifestEntry {
        path: path.into(),
        size,
        executable: exec,
        file_hash: h,
        chunks: if data.is_empty() { vec![] } else { vec![h] },
    }
}

fn sample_manifest() -> Manifest {
    Manifest::new(vec![
        entry("song/mix.wav", 3, false, b"wav"),
        entry("README.txt", 2, false, b"hi"),
        entry("bin/run.sh", 4, true, b"#!sh"),
    ])
    .unwrap()
}

fn sample_snapshot() -> Snapshot {
    Snapshot {
        manifest_id: sample_manifest().id(),
        parents: vec![Hash::of(b"parent")],
        author: "Alex".into(),
        timestamp: 1_700_000_000,
        message: "first take".into(),
    }
}

// Golden hashes are a file-format commitment. If one fails, don't update the constant:
// bump FORMAT_VERSION and document the change in docs/encoding.md.

#[test]
fn golden_empty_manifest() {
    let m = Manifest::new(vec![]).unwrap();
    assert_eq!(m.encode(), br#"{"entries":[],"format_version":1}"#);
    assert_eq!(m.id().to_hex(), GOLDEN_EMPTY_MANIFEST);
}

#[test]
fn golden_manifest() {
    let m = sample_manifest();
    assert_eq!(String::from_utf8(m.encode()).unwrap(), GOLDEN_MANIFEST_JSON);
    assert_eq!(m.id().to_hex(), GOLDEN_MANIFEST);
}

#[test]
fn golden_snapshot() {
    let s = sample_snapshot();
    assert_eq!(String::from_utf8(s.encode()).unwrap(), GOLDEN_SNAPSHOT_JSON);
    assert_eq!(s.id().to_hex(), GOLDEN_SNAPSHOT);
}

#[test]
fn golden_unicode_path() {
    // NFC "é" (U+00E9) is emitted as raw UTF-8, never \u-escaped.
    let m = Manifest::new(vec![entry("caf\u{e9}/\u{1f3b5}.wav", 0, false, b"")]).unwrap();
    let json = String::from_utf8(m.encode()).unwrap();
    assert!(json.contains("caf\u{e9}/\u{1f3b5}.wav"));
    assert_eq!(m.id().to_hex(), GOLDEN_UNICODE_MANIFEST);
}

#[test]
fn entry_input_order_does_not_matter() {
    let a = Manifest::new(vec![
        entry("a", 1, false, b"a"),
        entry("b", 1, false, b"b"),
        entry("c", 1, false, b"c"),
    ])
    .unwrap();
    let b = Manifest::new(vec![
        entry("c", 1, false, b"c"),
        entry("a", 1, false, b"a"),
        entry("b", 1, false, b"b"),
    ])
    .unwrap();
    assert_eq!(a.id(), b.id());
}

#[test]
fn duplicate_paths_rejected() {
    let r = Manifest::new(vec![entry("a", 1, false, b"x"), entry("a", 1, false, b"y")]);
    assert_eq!(r, Err(ModelError::DuplicatePath("a".into())));
}

#[test]
fn different_content_different_id() {
    let mut s = sample_snapshot();
    let id = s.id();
    s.message.push('!');
    assert_ne!(s.id(), id);
}

#[test]
fn parent_order_is_significant() {
    let mut a = sample_snapshot();
    a.parents = vec![Hash::of(b"1"), Hash::of(b"2")];
    let mut b = a.clone();
    b.parents.reverse();
    assert_ne!(a.id(), b.id());
}

#[test]
fn manifest_round_trip() {
    let m = sample_manifest();
    assert_eq!(Manifest::decode(&m.encode()).unwrap(), m);
}

#[test]
fn snapshot_round_trip() {
    let s = sample_snapshot();
    assert_eq!(Snapshot::decode(&s.encode()).unwrap(), s);
}

#[test]
fn string_escaping_round_trips() {
    let mut s = sample_snapshot();
    s.message = "quote \" backslash \\ newline \n tab \t nul \u{0} emoji \u{1f3b6}".into();
    assert_eq!(Snapshot::decode(&s.encode()).unwrap(), s);
}

#[test]
fn decode_rejects_non_canonical() {
    let pretty = format!(
        "{}\n",
        String::from_utf8(sample_snapshot().encode()).unwrap()
    );
    assert_eq!(
        Snapshot::decode(pretty.as_bytes()),
        Err(ModelError::NonCanonical)
    );
}

#[test]
fn decode_stored_skips_the_canonical_check_only_when_the_bytes_match_their_id() {
    let m = Manifest::new(vec![entry("a", 1, false, b"a"), entry("b", 2, true, b"bb")]).unwrap();
    let bytes = m.encode();
    assert_eq!(Manifest::decode_stored(&bytes, &m.id()).unwrap(), m);
    // Bytes that don't hash to the id they were asked for get the full check.
    let pretty = [bytes.as_slice(), b"\n"].concat();
    assert_eq!(
        Manifest::decode_stored(&pretty, &m.id()),
        Err(ModelError::NonCanonical)
    );
    // Trusted when they do: the store only ever holds manifests checked before they were put.
    assert_eq!(
        Manifest::decode_stored(&pretty, &Hash::of(&pretty)).unwrap(),
        m
    );
    assert_eq!(Manifest::decode(&pretty), Err(ModelError::NonCanonical));
}

#[test]
fn decode_rejects_unsorted_entries() {
    let json = format!(
        r#"{{"entries":[{},{}],"format_version":1}}"#,
        String::from_utf8(entry("b", 1, false, b"b").to_value_bytes()).unwrap(),
        String::from_utf8(entry("a", 1, false, b"a").to_value_bytes()).unwrap(),
    );
    assert_eq!(
        Manifest::decode(json.as_bytes()),
        Err(ModelError::NonCanonical)
    );
}

#[test]
fn decode_rejects_unknown_version() {
    let json = br#"{"entries":[],"format_version":2}"#;
    assert_eq!(
        Manifest::decode(json),
        Err(ModelError::UnsupportedVersion(2))
    );
}

impl ManifestEntry {
    fn to_value_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&self.to_value()).unwrap()
    }
}

const GOLDEN_EMPTY_MANIFEST: &str =
    "90de86d78492add4c2ef2ba1aa851700997df3fa29f705c3bed4a925ee2f068c";
const GOLDEN_MANIFEST_JSON: &str = r#"{"entries":[{"chunks":["85052e9aab1b67b6622d94a08441b09fd5b7aca61ee360416d70de5da67d86ca"],"executable":false,"file_hash":"85052e9aab1b67b6622d94a08441b09fd5b7aca61ee360416d70de5da67d86ca","path":"README.txt","size":2},{"chunks":["d30caf1bd6dc0e26e122353fb041afa001457f2f8392aa4ace74d5202e35fc95"],"executable":true,"file_hash":"d30caf1bd6dc0e26e122353fb041afa001457f2f8392aa4ace74d5202e35fc95","path":"bin/run.sh","size":4},{"chunks":["e492b95c88ee366e1d3725f172557b06b5a3e951221ef5c417e6cd8b2b15c75d"],"executable":false,"file_hash":"e492b95c88ee366e1d3725f172557b06b5a3e951221ef5c417e6cd8b2b15c75d","path":"song/mix.wav","size":3}],"format_version":1}"#;
const GOLDEN_MANIFEST: &str = "bf5649611843d93196ec98cee858e21353a713d967a949b8e74261ca683c72ff";
const GOLDEN_SNAPSHOT_JSON: &str = r#"{"author":"Alex","format_version":1,"manifest_id":"bf5649611843d93196ec98cee858e21353a713d967a949b8e74261ca683c72ff","message":"first take","parents":["ebdea6058df2230dc25b7a7c7b487b470c508c2e0a5119c96893c443de3a9e79"],"timestamp":1700000000}"#;
const GOLDEN_SNAPSHOT: &str = "dce02b3a136429455b370db7df6afc05149cb94cefca205512c833118b8c3c18";
const GOLDEN_UNICODE_MANIFEST: &str =
    "c41d1bec4b64aac8408325beb0399eb32c292accfe17851f103745e6af326963";

fn dir_manifest() -> Manifest {
    Manifest::with_dirs(
        vec![entry("a/x.txt", 1, false, b"x")],
        vec![
            "z/empty".into(),
            "a".into(),
            "a/sub".into(),
            "z/empty".into(),
        ],
    )
    .unwrap()
}

#[test]
fn dirs_are_sorted_deduped_and_only_the_empty_ones_are_kept() {
    // "a" holds a file, so it is implied; "a/sub" is empty and stays; "z/empty" listed twice.
    let m = dir_manifest();
    assert_eq!(m.dirs(), ["a/sub", "z/empty"]);
}

#[test]
fn manifests_without_dirs_encode_exactly_as_before() {
    let m = Manifest::with_dirs(sample_manifest().entries().to_vec(), vec![]).unwrap();
    assert_eq!(m.encode(), sample_manifest().encode());
    assert_eq!(m.id().to_hex(), GOLDEN_MANIFEST);
}

#[test]
fn golden_manifest_with_dirs() {
    let m = dir_manifest();
    let json = String::from_utf8(m.encode()).unwrap();
    assert!(
        json.starts_with(r#"{"dirs":["a/sub","z/empty"],"entries":["#),
        "{json}"
    );
    assert_eq!(m.id().to_hex(), GOLDEN_DIR_MANIFEST);
    assert_eq!(Manifest::decode(&m.encode()).unwrap(), m);
}

#[test]
fn decode_rejects_non_minimal_or_unsorted_dirs() {
    let id = |s: &str| Manifest::decode(s.as_bytes());
    // "a" is implied by a/x.txt, so listing it is not canonical.
    let file = r#"{"chunks":["0000000000000000000000000000000000000000000000000000000000000000"],"executable":false,"file_hash":"0000000000000000000000000000000000000000000000000000000000000000","path":"a/x.txt","size":1}"#;
    assert_eq!(
        id(&format!(
            r#"{{"dirs":["a"],"entries":[{file}],"format_version":1}}"#
        )),
        Err(ModelError::NonCanonical)
    );
    assert_eq!(
        id(r#"{"dirs":["b","a"],"entries":[],"format_version":1}"#),
        Err(ModelError::NonCanonical)
    );
    assert!(id(r#"{"dirs":["a","b"],"entries":[],"format_version":1}"#).is_ok());
    assert_eq!(
        id(r#"{"dirs":[1],"entries":[],"format_version":1}"#),
        Err(ModelError::Malformed("dirs"))
    );
}

#[test]
fn a_directory_cannot_share_a_path_with_a_file_or_sit_inside_one() {
    let f = || vec![entry("a", 1, false, b"x")];
    assert!(Manifest::with_dirs(f(), vec!["a".into()]).is_err());
    assert!(Manifest::with_dirs(f(), vec!["a/b".into()]).is_err());
    assert!(Manifest::new(vec![
        entry("a", 1, false, b"x"),
        entry("a/b", 1, false, b"y")
    ])
    .is_err());
}
const GOLDEN_DIR_MANIFEST: &str =
    "2417144328265a5f4eecc733a20646eff194e175c82022646e5805087451ff44";
