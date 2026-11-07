//! `stemma node` and `stemma peer`: this node's identity, and pairing with other nodes.

use super::CliResult;
use crate::client::host::{check_transport, parse_server_url};
use crate::client::http::Http;
use crate::peer::identity::{fingerprint, NodeKey};
use crate::peer::pull::{pull_project, HttpSource, Source};
use crate::repo::{pairing_proof, pairing_secret};
use crate::repo::{DataDir, Repo, INVITE_TTL_SECS};
use crate::server::peer::pairing_mac;
use clap::Subcommand;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Subcommand)]
pub enum NodeCommand {
    /// Show this node's name, public key and fingerprint (creating the key the first time).
    Show,
}

#[derive(Subcommand)]
pub enum PeerCommand {
    /// Make a one-time code (valid 15 minutes) for another node to pair with this one.
    Invite,
    /// Pair with another node using a code made by its `peer invite`. Run on the joining node.
    Add {
        /// Address of the other node, e.g. https://stemma.example.org or http://100.64.0.1:8080.
        url: String,
        /// The one-time code.
        #[arg(long)]
        code: String,
        /// What the other node should call this one (default: this computer's name).
        #[arg(long = "as")]
        as_name: Option<String>,
        /// What to call the other node here (default: the name it reports).
        #[arg(long)]
        name: Option<String>,
        /// Allow plain http:// to a public address (the code is a secret; prefer https or a VPN).
        #[arg(long)]
        insecure: bool,
    },
    /// List paired nodes and what each may read.
    List,
    /// Let a peer read a project (nothing is shared until you say so).
    Allow { peer: String, project: String },
    /// Stop a peer reading a project. Copies it already holds are not touched.
    Deny { peer: String, project: String },
    /// Unpair a node.
    Remove { peer: String },
    /// Show how each line copied from a peer compares with your line of the same name. Works
    /// offline: it looks at what the last pull brought in.
    Status {
        /// Only lines copied from this peer.
        peer: Option<String>,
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
    },
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn node_key(dd: &DataDir) -> Result<NodeKey, Box<dyn std::error::Error>> {
    Ok(NodeKey::load_or_create(dd.root(), &dd.tmp_dir())?)
}

pub fn node_command(dd: &DataDir, command: NodeCommand) -> CliResult {
    match command {
        NodeCommand::Show => {
            let key = node_key(dd)?;
            let pk = key.public_hex();
            println!("Name:        {}", crate::client::default_device_name());
            println!("Fingerprint: {}", fingerprint(&pk));
            println!("Public key:  {pk}");
            println!(
                "Key file:    {} (keep it private; it is this node's identity)",
                dd.root().join(crate::peer::identity::KEY_FILE).display()
            );
            Ok(())
        }
    }
}

pub fn peer_command(dd: &DataDir, repo: &mut Repo, command: PeerCommand) -> CliResult {
    match command {
        PeerCommand::Invite => {
            let key = node_key(dd)?;
            let code = repo.create_peer_invite()?;
            println!("Pairing code: {code}");
            println!(
                "Valid for {} minutes, one use. This node's fingerprint: {}",
                INVITE_TTL_SECS / 60,
                fingerprint(&key.public_hex())
            );
            println!("On the other node (it must be able to reach this one):");
            println!("  stemma peer add <this node's address> --code {code}");
            Ok(())
        }
        PeerCommand::Add {
            url,
            code,
            as_name,
            name,
            insecure,
        } => {
            let key = node_key(dd)?;
            let server = parse_server_url(&url)?;
            check_transport(&server, insecure)?;
            let me = as_name.unwrap_or_else(crate::client::default_device_name);
            let secret = pairing_secret(&code);
            let reply = Http::new(&server, None).signed(
                "POST",
                "/api/peer/pair",
                Some(&json!({ "proof": pairing_proof(&secret, &key.public_hex()), "name": me })),
                &key,
                now(),
            )?;
            if !reply.ok() {
                return Err(reply.body["error"]
                    .as_str()
                    .map_or_else(|| format!("status {}", reply.status), str::to_owned)
                    .into());
            }
            let (pubkey, their_name, mac) = (
                reply.body["pubkey"].as_str().unwrap_or(""),
                reply.body["name"].as_str().unwrap_or(""),
                reply.body["mac"].as_str().unwrap_or(""),
            );
            // Only a node that knew the code can have made this. If it doesn't match, whatever
            // answered is not the node that made the code, so nothing is stored.
            if mac != pairing_mac(&secret, pubkey, &key.public_hex()) {
                return Err("the other node could not prove it holds the pairing code; \
                     not paired (is something in the way of this connection?)"
                    .into());
            }
            let local = name.as_deref().unwrap_or(their_name);
            repo.add_peer(local, pubkey, Some(&server.base))?;
            println!(
                "Paired with {local:?} at {}. Its fingerprint: {}",
                server.base,
                fingerprint(pubkey)
            );
            println!("Check that fingerprint matches what `stemma node show` prints there.");
            println!("The other node must now run: stemma peer allow {me} <project>");
            Ok(())
        }
        PeerCommand::List => {
            let peers = repo.list_peers()?;
            if peers.is_empty() {
                println!("No peers. Pair one with: stemma peer invite");
                return Ok(());
            }
            for p in peers {
                let shared: Vec<String> = repo
                    .peer_projects(p.id)?
                    .into_iter()
                    .map(|(n, _)| n)
                    .collect();
                println!(
                    "{}  {}  {}  last seen {}",
                    p.name,
                    fingerprint(&p.pubkey),
                    p.url.as_deref().unwrap_or("(no address)"),
                    p.last_seen
                        .map_or("never".to_owned(), |t| crate::client::status::ago(
                            now().saturating_sub(t)
                        )),
                );
                println!(
                    "    may read: {}",
                    if shared.is_empty() {
                        "nothing".to_owned()
                    } else {
                        shared.join(", ")
                    }
                );
            }
            Ok(())
        }
        PeerCommand::Allow { peer, project } => {
            repo.allow_peer(&peer, &project)?;
            println!("{peer:?} may now read {project:?}.");
            Ok(())
        }
        PeerCommand::Deny { peer, project } => {
            repo.deny_peer(&peer, &project)?;
            println!("{peer:?} may no longer read {project:?}.");
            Ok(())
        }
        PeerCommand::Pull { peer, project } => pull_from(dd, repo, &peer, project.as_deref()),
        PeerCommand::Status { peer } => print_status(repo, peer.as_deref(), false),
        PeerCommand::Sync { peer, ff } => {
            pull_from(dd, repo, &peer, None)?;
            println!();
            print_status(repo, Some(&peer), ff)
        }
        PeerCommand::Remove { peer } => {
            repo.remove_peer(&peer)?;
            println!("Unpaired {peer:?}.");
            Ok(())
        }
    }
}

fn pull_from(dd: &DataDir, repo: &mut Repo, peer: &str, project: Option<&str>) -> CliResult {
    let p = repo.peer_by_name(peer)?;
    let url = p.url.as_deref().ok_or(
        "this peer has no address on record (it paired with us); pair from this side \
         with `peer invite` / `peer add` to pull from it",
    )?;
    let server = parse_server_url(url)?;
    check_transport(&server, false)?;
    let key = node_key(dd)?;
    let http = Http::new(&server, None);
    let src = HttpSource {
        http: &http,
        key: &key,
    };
    let shared = src.projects()?;
    let chosen: Vec<_> = shared
        .iter()
        .filter(|(n, _)| project.is_none_or(|w| w == n))
        .collect();
    if chosen.is_empty() {
        return Err(match project {
            Some(w) => format!("{peer:?} does not share a project named {w:?} with you"),
            None => format!("{peer:?} shares no projects with you yet"),
        }
        .into());
    }
    for (name, uid) in chosen {
        let r = pull_project(repo, &src, &p.name, &p.pubkey, name, uid)?;
        println!(
            "{}{}: {} new version(s), {} chunk(s), {}",
            r.name,
            if r.created { " (new here)" } else { "" },
            r.snapshots,
            r.chunks,
            crate::client::sync::human_bytes(r.bytes)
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
        for (line, head) in r.lines {
            println!("  {line} -> {}", &head.to_hex()[..12]);
        }
    }
    Ok(())
}

/// Prints each mirror's state; with `ff`, first moves the local lines that are simply behind.
fn print_status(repo: &mut Repo, peer: Option<&str>, ff: bool) -> CliResult {
    use crate::repo::LineSync;
    let key = match peer {
        Some(p) => Some(repo.peer_by_name(p)?.pubkey),
        None => None,
    };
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
        for m in mirrors {
            let state = m.state;
            let local = m.local.clone().unwrap_or_else(|| m.remote_line.clone());
            if ff && state == LineSync::FastForward {
                let head = repo
                    .line_head(project.id, &m.mirror)?
                    .ok_or("mirror has no head")?;
                repo.fast_forward(project.id, &local, &head)?;
                println!("  {local}: moved forward to match {}", m.mirror);
                continue;
            }
            let what = match state {
                LineSync::InSync => format!("same as {}", m.mirror),
                LineSync::FastForward => format!(
                    "{} is ahead; run `stemma peer sync <peer> --ff` (or merge in the web UI) to move forward",
                    m.mirror
                ),
                LineSync::Ahead => format!("ahead of {} (the peer gets your work when it pulls from you)", m.mirror),
                LineSync::Diverged => format!(
                    "diverged from {}: both have new versions. Merge in the web UI, or keep them as two lines",
                    m.mirror
                ),
                LineSync::New => format!(
                    "no line named {local:?} here yet; adopt it with: stemma fork {} --from {} --line {local}",
                    project.name, m.mirror
                ),
            };
            println!("  {local}: {what}");
        }
    }
    if !any {
        println!("Nothing copied from a peer yet. Pull with: stemma peer pull <peer>");
    }
    Ok(())
}
