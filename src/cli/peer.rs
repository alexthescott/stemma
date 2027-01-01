use super::CliResult;
use crate::identity::{fingerprint, NodeKey};
use crate::identity::{PubKey, SignFor};
use crate::net::host::{check_transport, parse_server_url};
use crate::net::http::Http;
use crate::peer::pairing::CallMe;
use crate::peer::pull::{preview_pull, HttpSource, ProjectPull, RemoteProject, Source};
use crate::peer::push::{plan_push, push_with_plan, HttpSink, PushPlan};
use crate::peer::PeerRef;
use crate::repo::{DataDir, LineSync, PictureMerge, ProjectId, Repo, INVITE_TTL_SECS};
use clap::{Args, Subcommand};
use serde_json::json;

#[derive(Subcommand, Clone)]
pub enum NodeCommand {
    /// Show this node's name, public key and fingerprint (creating the key the first time).
    Show,
    /// Write this node's identity key to a file, locked with a passphrase. Keep it somewhere other
    /// than this drive: without it, a store restored elsewhere is a new node to every peer.
    ExportKey {
        /// The file to write (refused if it exists).
        #[arg(long)]
        to: std::path::PathBuf,
    },
    /// Put back an identity key from `export-key` into this store (only where it has none, or
    /// already the same one).
    ImportKey {
        #[arg(long)]
        from: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
pub enum PeerCommand {
    /// Make a one-time code (valid 15 minutes) for another node to pair with this one.
    Invite {
        /// The address the other node should use to reach this one (e.g. the HTTPS Tailscale
        /// name). Defaults to this node's first `passkey_origins` entry when one is configured.
        #[arg(long)]
        address: Option<String>,
    },
    /// Pair with another node using a code made by its `peer invite`. Run on the joining node.
    Add(AddArgs),
    /// List paired nodes and what each may read.
    List,
    /// Let a peer read a project (nothing is shared until you say so).
    Allow { peer: String, project: String },
    /// Stop a peer reading a project. Copies it already holds are not touched.
    Deny { peer: String, project: String },
    /// Whether projects may be cloned to a peer: `on`, `off`, or `default` (on between one
    /// person's nodes, off between two people's). Off keeps what was already allowed; it stops
    /// new grants and hides those projects from the peer's listing.
    Cloning { peer: String, setting: Cloning },
    /// Whether a peer may vouch for its people signing in here: `on` or `off` (the default). Off
    /// also signs out everyone it signed in.
    Signin { peer: String, setting: Switch },
    /// Change where a peer is reached; the pairing itself, the keys, is untouched.
    Address {
        peer: String,
        /// Its new address, e.g. https://stemma.example.org or http://100.64.0.1:8080.
        #[arg(required_unless_present = "clear")]
        url: Option<String>,
        /// Forget its address: then only the peer can start a transfer, and nobody signs in
        /// through it.
        #[arg(long, conflicts_with = "url")]
        clear: bool,
    },
    /// Let a peer push versions into a project. They arrive as `<line>@<peer>` copies; none of
    /// your own lines is ever moved by a push.
    AllowPush { peer: String, project: String },
    /// Stop a peer pushing into a project. What it already pushed stays.
    DenyPush { peer: String, project: String },
    /// Send your own lines of a project to a peer (it must have allowed pushes for the project).
    /// They arrive there as `<line>@<you>`; the people there merge them.
    Push {
        peer: String,
        project: String,
        /// Only these lines (repeat for several); default: every line of your own.
        #[arg(long = "line")]
        lines: Vec<String>,
        /// Show what would be sent, send nothing.
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Ask a peer what it has that you don't (new versions, new lines, how much to download)
    /// without downloading anything.
    Check {
        peer: String,
        /// Only this project (by the peer's name for it); default: everything it shares.
        project: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Unpair a node.
    Remove { peer: String },
    /// Show how each line copied from a peer compares with your line of the same name. Works
    /// offline: it looks at what the last pull brought in.
    Status {
        /// Only lines copied from this peer.
        peer: Option<String>,
        /// Print a JSON array (for the sync page and scripts) instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Pull from a peer, then show where you stand. Your own lines never move unless you pass
    /// `--ff`, which moves only lines that are strictly behind the peer's (nothing is lost).
    Sync {
        peer: String,
        /// Move local lines forward where the peer is simply ahead.
        #[arg(long)]
        ff: bool,
    },
    /// Copy a peer's history of the projects it shares with us. Only adds: the peer's lines
    /// appear here as `<line>@<peer>`, and nothing of yours is moved or overwritten.
    Pull {
        peer: String,
        /// Only this project (by the peer's name for it); default: everything it shares.
        project: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
pub struct AddArgs {
    /// Address of the other node, e.g. https://stemma.example.org or http://100.64.0.1:8080.
    pub url: String,
    /// The one-time code.
    #[arg(long)]
    pub code: String,
    /// What the other node should call this one (default: this computer's name).
    #[arg(long = "as")]
    pub as_name: Option<String>,
    /// What to call the other node here (default: the name it reports).
    #[arg(long)]
    pub name: Option<String>,
    /// Where the other node can reach THIS one (e.g. http://100.64.0.2:8080), so it can fetch
    /// from and push to you too. Without it, only you can start a transfer.
    #[arg(long)]
    pub my_url: Option<String>,
}

use crate::platform::now_secs as now;

pub fn node_key(dd: &DataDir) -> Result<NodeKey, Box<dyn std::error::Error>> {
    Ok(NodeKey::load_or_create(dd.root(), &dd.tmp_dir())?)
}

pub fn node_command(dd: &DataDir, command: NodeCommand) -> CliResult {
    match command {
        NodeCommand::Show => {
            // Opening the store first refuses a lost key rather than making a new one.
            Repo::open_reader(dd)?;
            let key = node_key(dd)?;
            let pk = key.public_hex();
            println!("Name:        {}", crate::client::default_device_name());
            println!("Fingerprint: {}", fingerprint(&pk));
            println!("Public key:  {pk}");
            println!("Node id:     {} (Ed25519 + ML-DSA-87)", key.id());
            println!(
                "Key files:   {} and {} (keep both private; together they are this node's identity)",
                dd.root().join(crate::identity::KEY_FILE).display(),
                dd.root().join(crate::identity::PQ_KEY_FILE).display()
            );
            Ok(())
        }
        NodeCommand::ExportKey { to } => {
            use crate::identity::export;
            if to.exists() {
                return Err(format!("{} already exists", to.display()).into());
            }
            let first = rpassword::prompt_password(format!(
                "Passphrase for the export (at least {} characters): ",
                export::MIN_PASSPHRASE
            ))?;
            if first != rpassword::prompt_password("Repeat passphrase: ")? {
                return Err("passphrases do not match".into());
            }
            let text = export::export(dd.root(), &first)?;
            let mut f = crate::platform::private_file(&to, true)?;
            std::io::Write::write_all(&mut f, text.as_bytes())?;
            f.sync_all()?;
            println!(
                "Wrote {}. Keep it and its passphrase somewhere other than this drive.",
                to.display()
            );
            println!("To restore: stemma node import-key --from {}", to.display());
            Ok(())
        }
        NodeCommand::ImportKey { from } => {
            use crate::identity::export;
            let text = std::fs::read_to_string(&from)
                .map_err(|e| format!("cannot read {}: {e}", from.display()))?;
            let passphrase = rpassword::prompt_password("Passphrase: ")?;
            let seeds = export::open(&text, &passphrase)?;
            match export::import(dd.root(), &dd.tmp_dir(), &seeds)? {
                export::Imported::AlreadyThese => println!("This store already has that key."),
                export::Imported::Written => {
                    let id = node_key(dd)?.id();
                    println!("Restored the identity key; this store is node {id} again.");
                }
            }
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Switch {
    On,
    Off,
}

/// `peer cloning`: whether projects may be cloned to a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Cloning {
    On,
    Off,
    /// On between one person's nodes, off between two people's.
    Default,
}

impl Cloning {
    /// As stored: `None` for the pairing's default.
    fn as_setting(self) -> Option<bool> {
        match self {
            Cloning::On => Some(true),
            Cloning::Off => Some(false),
            Cloning::Default => None,
        }
    }
}

pub fn peer_command(dd: &DataDir, repo: &mut Repo, command: PeerCommand) -> CliResult {
    match command {
        PeerCommand::Invite { address } => invite(dd, repo, address),
        PeerCommand::Add(args) => add(dd, repo, args),
        PeerCommand::List => list(repo),
        PeerCommand::Cloning { peer, setting } => set_cloning(repo, &peer, setting),
        PeerCommand::Signin { peer, setting } => set_signin(repo, &peer, setting == Switch::On),
        PeerCommand::Address { peer, url, .. } => set_address(repo, &peer, url.as_deref()),
        PeerCommand::Allow { peer, project } => allow_reading(repo, &peer, &project),
        PeerCommand::Deny { peer, project } => {
            repo.deny_peer(&peer, &project)?;
            println!("{peer:?} may no longer read {project:?}.");
            Ok(())
        }
        PeerCommand::AllowPush { peer, project } => {
            repo.allow_push(&peer, &project)?;
            println!(
                "{peer:?} may now push into {project:?} (their lines arrive as `<line>@{peer}`)."
            );
            Ok(())
        }
        PeerCommand::DenyPush { peer, project } => {
            repo.deny_push(&peer, &project)?;
            println!("{peer:?} may no longer push into {project:?}.");
            Ok(())
        }
        PeerCommand::Push {
            peer,
            project,
            lines,
            dry_run: true,
            json,
        } => preview_push(dd, repo, &peer, &project, &lines, json),
        PeerCommand::Push {
            peer,
            project,
            lines,
            dry_run: false,
            json,
        } => push_to(dd, repo, &peer, &project, &lines, json),
        PeerCommand::Check {
            peer,
            project,
            json,
        } => check_peer(dd, repo, &peer, project.as_deref(), json),
        PeerCommand::Pull {
            peer,
            project,
            json,
        } => pull_from(dd, repo, &peer, project.as_deref(), json),
        PeerCommand::Status { peer, json: true } => print_status_json(repo, peer.as_deref()),
        PeerCommand::Status { peer, json: false } => {
            print_status(repo, peer.as_deref(), Behind::Report)
        }
        PeerCommand::Sync { peer, ff } => sync_with(dd, repo, &peer, ff),
        PeerCommand::Remove { peer } => {
            let gone = repo.remove_peer(&peer)?;
            println!("Unpaired {peer:?}.");
            match crate::peer::unpair::tell(&node_key(dd)?, &gone) {
                Ok(true) => println!("{peer} was told and removed its side too."),
                Ok(false) => {}
                Err(e) => println!(
                    "Could not tell {peer} ({e}); it keeps its side until its admin unpairs, \
                     but nothing it asks for is answered here."
                ),
            }
            Ok(())
        }
    }
}

fn set_signin(repo: &mut Repo, peer: &str, allowed: bool) -> CliResult {
    repo.set_peer_signin(peer, allowed)?;
    if !allowed {
        println!("{peer:?} may no longer sign its people in here; anyone it had is signed out.");
        return Ok(());
    }
    println!(
        "{peer:?} may now sign its people in here. They see no projects until you share some."
    );
    if repo.peer_by_name(peer)?.url.is_none() {
        println!("It has no address yet, so it isn't offered: stemma peer address {peer} <url>");
    }
    Ok(())
}

fn set_address(repo: &mut Repo, peer: &str, url: Option<&str>) -> CliResult {
    repo.set_peer_url(peer, url.map(str::trim))?;
    match url {
        Some(url) => println!("{peer:?} is now reached at {}.", url.trim()),
        None => println!("{peer:?} has no address now."),
    }
    Ok(())
}

fn set_cloning(repo: &mut Repo, peer: &str, setting: Cloning) -> CliResult {
    repo.set_peer_cloning(peer, setting.as_setting())?;
    let allowed = repo.cloning_allowed(peer)?;
    println!(
        "Cloning to {peer:?} is {} ({}).",
        if allowed { "on" } else { "off" },
        if setting == Cloning::Default {
            "the default for this pairing"
        } else {
            "set by you"
        }
    );
    Ok(())
}

fn allow_reading(repo: &mut Repo, peer: &str, project: &str) -> CliResult {
    if !repo.cloning_allowed(peer)? {
        return Err(format!(
            "cloning is off for {peer:?}; turn it on first: stemma peer cloning {peer} on"
        )
        .into());
    }
    repo.allow_peer(peer, project)?;
    println!("{peer:?} may now read {project:?}.");
    Ok(())
}

fn sync_with(dd: &DataDir, repo: &mut Repo, peer: &str, ff: bool) -> CliResult {
    pull_from(dd, repo, peer, None, false)?;
    println!();
    let behind = if ff {
        Behind::FastForward
    } else {
        Behind::Report
    };
    print_status(repo, Some(peer), behind)
}

fn invite(dd: &DataDir, repo: &mut Repo, address: Option<String>) -> CliResult {
    let key = node_key(dd)?;
    let address = address
        .or_else(|| dd.config.public_urls.first().cloned())
        .or_else(|| dd.config.passkey_origins.first().cloned());
    let code = repo.create_peer_invite()?;
    println!("Pairing code: {code}");
    println!(
        "Valid for {} minutes, one use. This node's fingerprint: {}",
        INVITE_TTL_SECS / 60,
        fingerprint(&key.public_hex())
    );
    println!("On the other node (it must be able to reach this one):");
    match address {
        Some(a) => println!("  stemma peer add {a} --code {code}"),
        None => println!(
            "  stemma peer add <this node's address> --code {code}\n  (no address known: rerun with --address <https address of this node>)"
        ),
    }
    Ok(())
}

fn add(dd: &DataDir, repo: &mut Repo, args: AddArgs) -> CliResult {
    let AddArgs {
        url,
        code,
        as_name,
        name,
        my_url,
    } = args;
    let key = node_key(dd)?;
    let device = crate::repo::fit_peer_name(&crate::client::default_device_name());
    let call_me = as_name
        .as_deref()
        .map_or(CallMe::Like(&device), CallMe::Exactly);
    // The other node can only start a transfer if it knows where we are.
    let my_url = my_url.or_else(|| dd.config.public_urls.first().cloned());
    let known = repo.peers_with_wire_keys()?;
    crate::peer::pairing::check_not_replaced(&known, &url)?;
    if let Some(name) = &name {
        crate::peer::pairing::check_name_free(&known, name, &url)?;
    }
    let joined = crate::peer::pairing::join(&key, &url, &code, call_me, my_url.as_deref())?;
    let wanted = name.unwrap_or_else(|| crate::repo::fit_peer_name(&joined.name));
    let wanted = repo.free_peer_name(&wanted, &joined.pubkey)?;
    let (peer, paired) = repo.pair_peer(&wanted, &joined.pubkey, Some(&joined.url))?;
    let local = peer.name;
    if paired == crate::repo::Paired::Already {
        println!(
            "Already paired with this node as {local:?}; kept that name and saved its address."
        );
    }
    match crate::peer::bind::exchange(&key, &joined.url, &joined.pubkey) {
        Ok(Some(b)) => {
            repo.accept_binding(&b)?;
            println!("Bound post-quantum (ML-DSA) keys with {local:?}.");
        }
        Ok(None) => {
            println!("{local:?} runs an older version; its ML-DSA key binds once it updates.")
        }
        Err(e) => eprintln!(
            "Could not bind ML-DSA keys with {local:?} yet ({e}); it is tried again at each start."
        ),
    }
    let (pubkey, server) = (&joined.pubkey, &joined.url);
    println!(
        "Paired with {local:?} at {server}. Its fingerprint: {}",
        fingerprint(pubkey)
    );
    println!("Check that fingerprint matches what `stemma node show` prints there.");
    println!(
        "The other node must now run: stemma peer allow {} <project>",
        joined.me
    );
    Ok(())
}

fn list(repo: &Repo) -> CliResult {
    let peers = repo.list_peers()?;
    if peers.is_empty() {
        println!("No peers. Pair one with: stemma peer invite");
        return Ok(());
    }
    for p in peers {
        let pushable: Vec<String> = repo
            .peer_push_projects(p.id)?
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let shared: Vec<String> = repo
            .peer_projects(p.id)?
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let pq = repo
            .peer_key(&p.pubkey, crate::identity::Alg::MlDsa87)?
            .is_some();
        println!(
            "{}  {}  {}  {}  last seen {}",
            p.name,
            fingerprint(&repo.wire_key(&p)?),
            if pq { "post-quantum" } else { "ed25519 only" },
            p.url.as_deref().unwrap_or("(no address)"),
            p.last_seen
                .map_or("never".to_owned(), |t| crate::client::status::ago(
                    now().saturating_sub(t)
                )),
        );
        println!("    may read: {}", names_or_nothing(&shared));
        println!("    may push into: {}", names_or_nothing(&pushable));
        if p.signin_allowed {
            println!("    may sign its people in here");
        }
    }
    Ok(())
}

fn names_or_nothing(names: &[String]) -> String {
    if names.is_empty() {
        "nothing".to_owned()
    } else {
        names.join(", ")
    }
}

/// A paired node reached over HTTP, and the key this node signs to it with.
struct Reached {
    peer: crate::repo::Peer,
    http: Http,
    key: NodeKey,
}

impl Reached {
    fn signer(&self) -> SignFor<'_> {
        SignFor {
            key: &self.key,
            to: &self.peer.pubkey,
        }
    }

    fn sink(&self) -> HttpSink<'_> {
        HttpSink {
            http: &self.http,
            signer: self.signer(),
        }
    }
}

fn connect(dd: &DataDir, repo: &Repo, peer: &str) -> Result<Reached, Box<dyn std::error::Error>> {
    let p = repo.peer_by_name(peer)?;
    let url = p.url.as_deref().ok_or(
        "this peer has no address on record (it paired with us); pair from this side \
         with `peer invite` / `peer add` to reach it",
    )?;
    let server = parse_server_url(url)?;
    check_transport(&server)?;
    if let Some(announced) = crate::peer::pairing::announced_key(url) {
        let pinned = repo.wire_key(&p)?;
        if *announced != *pinned {
            return Err(
                crate::peer::pairing::key_changed(&p.name, url, &pinned, &announced).into(),
            );
        }
    }
    let key = node_key(dd)?;
    Ok(Reached {
        http: Http::new(&server, None),
        peer: p,
        key,
    })
}

fn room_for_new_data(dd: &DataDir, repo: &Repo) -> Result<Option<u64>, Box<dyn std::error::Error>> {
    Ok(
        crate::repo::storage::capacity_now(repo.blobs(), dd.config.storage_limit_bytes, dd.root())?
            .room(),
    )
}

fn chosen_projects(
    shared: Vec<(String, String)>,
    peer: &str,
    project: Option<&str>,
) -> Result<Vec<(String, String)>, Box<dyn std::error::Error>> {
    let chosen: Vec<_> = shared
        .into_iter()
        .filter(|(n, _)| project.is_none_or(|w| w == n))
        .collect();
    if chosen.is_empty() {
        return Err(match project {
            Some(w) => format!("{peer:?} does not share a project named {w:?} with you"),
            None => format!("{peer:?} shares no projects with you yet"),
        }
        .into());
    }
    Ok(chosen)
}

fn pull_from(
    dd: &DataDir,
    repo: &mut Repo,
    peer: &str,
    project: Option<&str>,
    json: bool,
) -> CliResult {
    let c = connect(dd, repo, peer)?;
    let src = HttpSource {
        http: &c.http,
        signer: c.signer(),
    };
    let mut reports = Vec::new();
    let listed = src.projects()?;
    // Asking for everything also notices projects the peer stopped sharing; they stay here.
    let unshared = if project.is_none() {
        crate::peer::pull::note_unshared(repo, PeerRef::of(&c.peer), &listed)?
    } else {
        Vec::new()
    };
    if !json {
        for name in &unshared {
            println!("{name}: {peer} no longer shares this project; it is kept here as it was");
        }
    }
    let chosen = chosen_projects(listed, peer, project)?;
    // Set when the server started this pull; only projects new here count as arriving.
    let arrivals = crate::peer::arriving::ArrivalFile::from_env();
    let mut waiting: Vec<String> = Vec::new();
    if arrivals.is_some() {
        for (name, uid) in &chosen {
            if repo.project_by_uid(uid)?.is_none() {
                waiting.push(name.clone());
            }
        }
    }
    for (name, uid) in chosen {
        let room = room_for_new_data(dd, repo)?;
        let arriving = waiting.contains(&name);
        waiting.retain(|w| *w != name);
        let state = |done: u64, total: u64| crate::peer::arriving::Arriving {
            current: Some(crate::peer::arriving::Current {
                name: name.clone(),
                done,
                total,
            }),
            waiting: waiting.clone(),
        };
        if let (true, Some(file)) = (arriving, &arrivals) {
            file.write(&state(0, 0), true);
        }
        let r = crate::peer::pull::pull_project_reporting(
            repo,
            &src,
            PeerRef::of(&c.peer),
            RemoteProject {
                name: &name,
                uid: &uid,
            },
            room,
            &|done, total| {
                if let (true, Some(file)) = (arriving, &arrivals) {
                    file.write(&state(done, total), done == 0 || done >= total);
                }
            },
        )?;
        if let Some((pid, _)) = repo.project_by_uid(&uid)? {
            repo.note_peer_activity(c.peer.id, pid, "fetch")?;
        }
        if json {
            reports.push(pull_report_json(&r));
        } else {
            print_pull_report(&r, peer);
        }
    }
    if json {
        println!("{}", json!({ "projects": reports }));
    }
    Ok(())
}

fn pull_report_json(r: &ProjectPull) -> serde_json::Value {
    json!({
        "project": r.name, "created": r.created, "snapshots": r.snapshots,
        "nothing_of_its_own": r.nothing_of_its_own,
        "chunks": r.chunks, "bytes": r.bytes,
        "unsigned": r.unsigned, "unknown_signer": r.unknown_signer,
        "access": {"set": r.access.set, "removed": r.access.removed, "waiting": r.access.waiting},
        "picture": match r.picture {
            PictureMerge::Same => "same",
            PictureMerge::Kept => "kept",
            PictureMerge::Replaced => "replaced",
        },
        "picture_skipped": r.picture_skipped,
        "meta_skipped": r.meta_skipped,
        "access_skipped": r.access_skipped,
        "lines": r.lines.iter().map(|(l, h)| json!({"line": l, "head": h.to_hex()})).collect::<Vec<_>>(),
        "removals": r.removals.iter().map(|x| json!({
            "kind": x.kind.as_str(), "line": x.line, "lost": x.lost,
            "old_head": x.old_head.map(crate::model::Hash::to_hex), "new_head": x.new_head.map(crate::model::Hash::to_hex),
        })).collect::<Vec<_>>(),
    })
}

fn print_pull_report(r: &ProjectPull, peer: &str) {
    if r.nothing_of_its_own {
        println!("{}: {}", r.name, nothing_of_its_own(peer));
        return;
    }
    println!(
        "{}{}: {} new version(s), {} chunk(s), {}",
        r.name,
        if r.created { " (new here)" } else { "" },
        r.snapshots,
        r.chunks,
        crate::human::bytes(r.bytes)
    );
    if r.unsigned > 0 || r.unknown_signer > 0 {
        println!(
            "  note: {} new version(s) are unsigned and {} are signed only by keys you have not paired with",
            r.unsigned, r.unknown_signer
        );
    }
    let m = r.meta;
    if m.labels + m.notes_added + m.notes_deleted > 0 {
        println!(
            "  {} label(s) updated, {} note(s) added, {} note(s) deleted",
            m.labels, m.notes_added, m.notes_deleted
        );
    }
    if let Some(why) = &r.meta_skipped {
        println!("  labels and notes were not synced this time: {why}");
    }
    if r.picture == PictureMerge::Replaced {
        println!("  the project's picture was replaced by {peer}'s");
    }
    if let Some(why) = &r.picture_skipped {
        println!("  the project's picture was not synced this time: {why}");
    }
    let a = &r.access;
    if a.set + a.removed + a.waiting > 0 {
        println!(
            "  access from {peer}: {} set, {} ended, {} waiting for a first sign-in",
            a.set, a.removed, a.waiting
        );
    }
    if let Some(why) = &r.access_skipped {
        println!("  access was not brought in step this time: {why}");
    }
    for x in &r.removals {
        println!("  {}", x.describe(peer));
    }
    for (line, head) in &r.lines {
        println!("  {line} -> {}", &head.to_hex()[..12]);
    }
}

fn nothing_of_its_own(peer: &str) -> String {
    format!(
        "{peer} has no version of its own in this project yet, so there is nothing to copy. A node \
         passes on only its own lines, never its copies of another node's: ask {peer} to bring a \
         line forward (stemma peer sync <node> --ff, or merge on its project page), or pair with \
         the node the project came from."
    )
}

/// Downloads and changes nothing.
fn check_peer(
    dd: &DataDir,
    repo: &Repo,
    peer: &str,
    project: Option<&str>,
    json: bool,
) -> CliResult {
    let c = connect(dd, repo, peer)?;
    let src = HttpSource {
        http: &c.http,
        signer: c.signer(),
    };
    let room = room_for_new_data(dd, repo)?;
    let mut out = Vec::new();
    for (name, uid) in chosen_projects(src.projects()?, peer, project)? {
        out.push(preview_pull(
            repo,
            &src,
            &c.peer.pubkey,
            RemoteProject {
                name: &name,
                uid: &uid,
            },
        )?);
    }
    if json {
        println!("{}", json!({ "projects": out, "room": room }));
        return Ok(());
    }
    for pv in &out {
        if pv.nothing_of_its_own {
            println!("{}: {}", pv.project, nothing_of_its_own(peer));
            continue;
        }
        println!(
            "{}{}: {} new version(s), about {} to download",
            pv.project,
            if pv.new_project { " (new here)" } else { "" },
            pv.snapshots,
            crate::human::bytes(pv.est_bytes)
        );
        for l in &pv.lines {
            println!("  {}: {}", l.line, l.change);
        }
        if pv.picture_differs {
            println!("  newer picture");
        }
    }
    Ok(())
}

/// A push worked out against the peer: what it lacks of the project's lines.
struct PlannedPush {
    to: Reached,
    pid: ProjectId,
    uid: String,
    plan: PushPlan,
}

fn plan_push_to(
    dd: &DataDir,
    repo: &Repo,
    peer: &str,
    project: &str,
    lines: &[String],
) -> Result<PlannedPush, Box<dyn std::error::Error>> {
    let to = connect(dd, repo, peer)?;
    let pid = repo.project_id(project)?;
    let uid = repo.project_uid(project)?;
    let plan = plan_push(repo, &to.sink(), &uid, pid, lines)?;
    Ok(PlannedPush { to, pid, uid, plan })
}

/// `peer push --dry-run`: shows what would be sent and sends nothing.
fn preview_push(
    dd: &DataDir,
    repo: &Repo,
    peer: &str,
    project: &str,
    lines: &[String],
    json: bool,
) -> CliResult {
    let p = plan_push_to(dd, repo, peer, project, lines)?;
    print_push_plan(&p.plan, json)
}

fn push_to(
    dd: &DataDir,
    repo: &mut Repo,
    peer: &str,
    project: &str,
    lines: &[String],
    json: bool,
) -> CliResult {
    let p = plan_push_to(dd, repo, peer, project, lines)?;
    let report = push_with_plan(repo, &p.to.sink(), &p.uid, &p.plan)?;
    repo.note_peer_activity(p.to.peer.id, p.pid, "push")?;
    if json {
        println!("{}", json!({ "report": report, "peer": p.to.peer.name }));
    } else {
        println!(
            "Pushed {} version(s), {} piece(s), {}. On {peer} the lines are: {}",
            report.snapshots,
            report.chunks,
            crate::human::bytes(report.bytes),
            report.lines.join(", ")
        );
    }
    Ok(())
}

fn print_push_plan(plan: &PushPlan, json: bool) -> CliResult {
    if json {
        println!("{}", serde_json::to_string(plan)?);
        return Ok(());
    }
    println!(
        "Would send {} version(s), {} file list(s) and {} piece(s), about {}.",
        plan.snapshots.len(),
        plan.manifests,
        plan.chunks,
        crate::human::bytes(plan.est_bytes)
    );
    for (l, _) in &plan.lines {
        println!(
            "  {l} -> arrives as {l}@{}",
            crate::client::default_device_name()
        );
    }
    Ok(())
}

/// What `peer status` / `peer sync` does with a local line that is simply behind its mirror.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Behind {
    Report,
    FastForward,
}

/// The key of the peer named `peer`, or `None` for every peer.
fn peer_key(repo: &Repo, peer: Option<&str>) -> Result<Option<PubKey>, Box<dyn std::error::Error>> {
    Ok(match peer {
        Some(p) => Some(repo.peer_by_name(p)?.pubkey),
        None => None,
    })
}

fn print_status_json(repo: &mut Repo, peer: Option<&str>) -> CliResult {
    let key = peer_key(repo, peer)?;
    let mut rows = Vec::new();
    for project in repo.projects()? {
        for m in repo.mirror_status(project.id)? {
            if key.as_ref().is_some_and(|k| *k != m.peer_pubkey) {
                continue;
            }
            rows.push(json!({
                "project": project.name,
                "peer": m.peer_name,
                "mirror": m.mirror,
                "remote_line": m.remote_line,
                "local_line": m.local,
                "state": m.state.as_str(),
            }));
        }
    }
    println!("{}", serde_json::to_string(&rows)?);
    Ok(())
}

fn print_status(repo: &mut Repo, peer: Option<&str>, behind: Behind) -> CliResult {
    let key = peer_key(repo, peer)?;
    let mut any = false;
    for project in repo.projects()? {
        let mirrors: Vec<_> = repo
            .mirror_status(project.id)?
            .into_iter()
            .filter(|m| key.as_ref().is_none_or(|k| *k == m.peer_pubkey))
            .collect();
        if mirrors.is_empty() {
            continue;
        }
        any = true;
        println!("{}:", project.name);
        print_removals(repo, project.id, key.as_ref())?;
        for m in mirrors {
            let local = m.local.clone().unwrap_or_else(|| m.remote_line.clone());
            if behind == Behind::FastForward && m.state == LineSync::FastForward {
                let head = repo
                    .line_head(project.id, &m.mirror)?
                    .ok_or("mirror has no head")?;
                repo.fast_forward(project.id, &local, &head)?;
                println!("  {local}: moved forward to match {}", m.mirror);
                continue;
            }
            println!(
                "  {local}: {}",
                describe_line(m.state, &local, &m.mirror, &project.name)
            );
        }
    }
    if !any {
        println!("Nothing copied from a peer yet. Pull with: stemma peer pull <peer>");
    }
    Ok(())
}

/// What the other node removed (kept here) until a project admin dismisses it.
fn print_removals(repo: &mut Repo, project: ProjectId, key: Option<&PubKey>) -> CliResult {
    for r in repo.removals(project)? {
        if key.is_some_and(|k| *k != r.peer_key) {
            continue;
        }
        let who = repo
            .peer_by_key(&r.peer_key)?
            .map_or_else(|| "another node".to_owned(), |p| p.name);
        let x = crate::peer::pull::Removed::from_record(repo, &r)?;
        println!("  ! {}", x.describe(&who));
    }
    Ok(())
}

fn describe_line(state: LineSync, local: &str, mirror: &str, project: &str) -> String {
    match state {
        LineSync::InSync => format!("same as {mirror}"),
        LineSync::FastForward => format!(
            "{mirror} is ahead; run `stemma peer sync <peer> --ff` (or merge in the web UI) to move forward"
        ),
        LineSync::Ahead => {
            format!("ahead of {mirror} (the peer gets your work when it pulls from you)")
        }
        LineSync::Diverged => format!(
            "diverged from {mirror}: both have new versions. Merge in the web UI, or keep them as two lines"
        ),
        LineSync::New => format!(
            "no line named {local:?} here yet; adopt it with: stemma fork {project} --from {mirror} --line {local}"
        ),
    }
}
