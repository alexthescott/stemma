# Threat model: who can reach what

What Stemma protects, from whom, and what it does not. Read with `docs/hosting.md` (how a node is
reached) and `docs/sync-model.md` (accounts, signing in with another node).

## Where the secrets are

| Secret | Where | Protected by |
|---|---|---|
| Every file and version | `<data_dir>/objects` (the USB drive on the live node) | nothing but the disk itself |
| Accounts, password hashes, passkey public keys, session hashes | `<data_dir>/meta.db` | argon2id hashes; owner-only file |
| **Node key** (signs versions, proves this node to its peers) | `<data_dir>/node.key` | owner-only mode / ACL, which only the OS that mounted the drive honours |
| This computer's sign-ins to nodes (tokens) | the client config directory | owner-only file; **not** on the USB |
| Browser session | cookie; only its hash is stored | HttpOnly, SameSite=Lax, CSRF token |

## Three kinds of person

1. **Someone on the network** (LAN, tailnet, the internet through a tunnel). Stopped by sign-in,
   the rate limiter, the exposure guard and, for changes to the machine, the rule that they only
   work from a browser on that computer. See `docs/hosting.md`.
2. **Someone at the machine, as another user or process.** `127.0.0.1` is open to every local
   process. Admin changes to the machine need a passkey made for `localhost`, so a process that
   only reaches the port cannot make them; reading what a signed-in session can read is a
   different matter and is not stopped here.
3. **Someone holding the drive** (taken, borrowed, or booted from another OS). File modes and
   ACLs do not travel with a drive: any other OS reads everything on it. **Stemma does not hide
   data from this person.** Only disk encryption does (APFS encrypted volume or FileVault on
   macOS, BitLocker on Windows, LUKS on Linux). Run the store on an encrypted volume.

   What they can do with an unencrypted drive that Stemma could make harder:
   - read every file (not preventable without encryption);
   - add themselves as an admin by editing `meta.db` (not preventable on the same disk);
   - copy `node.key` and speak as this node to its peers. Only this one is worth fixing, because the
     key doesn't need to live on the data drive. See the to-dos below.

## Admin

- Admin is lent only to your own node. An account another node vouches for is a member, and can be
  made an admin here only while that node is paired as the same person's own (`Repo::may_be_admin`). Marking
  the pairing `other`, or unpairing, takes the role away and signs them out at once. Such an admin never
  counts as the last admin, so the node can't be left run only by a guest. It has no passkey made here, so
  signing in through its home node *from a browser on this computer* stands in for the passkey check for ten
  minutes; from anywhere else it is an admin who can change nothing on the machine. That check is weaker than
  a `localhost` passkey (it trusts the locality headers and the home node), which is the cost of the choice.
  For anyone else on a paired node, make a separate account here.
- Moving an account's home (`docs/sync-model.md`) needs both the person's fresh credential on this node and their
  confirmation on the new home, in a message signed with its own purpose (`move-home`), so neither a sign-in nor a
  same-account pairing can be replayed as one. After it the account is vouched: a member, never an admin. API tokens
  made before the move outlive the vouched day-long session; that is the cost of not breaking the person's clients,
  and unpairing the new home or turning its sign-in off ends them.
- A node admin acts only on the node. The exceptions only reduce harm: unpairing, turning sign-in or cloning off, and
  marking a pairing `other` work from any device without a passkey (`session::harm_reducing`, with a small body limit).
  Anything that turns something on needs the at-computer passkey.
- Access travels only from a same-account pairing, or as owners at the first clone, and is dropped when the pairing
  is removed or marked `other`. A removal another node makes shows as a record on the project page; nothing is deleted.
- An admin with a passkey signs in with it. A password is refused for that account at any address
  where it holds a passkey (each passkey records its `rp_id`; one for `localhost` doesn't block a phone
  on the LAN). The refusal comes after the right password, so it doesn't reveal who has a passkey. If the passkey is lost,
  `stemma user reset` on the computer with the data folder is the way back in; it also removes the
  account's passkeys, tokens and sessions.
- A password still gets an API token (`/api/token-login`) for an admin with a passkey: the command
  line and folder sync have no passkey. A token can't change accounts or this computer
  (`require_admin_browser`), so it reaches only that person's projects.
- An admin session lasts twelve hours, anyone else's thirty days.
- Changing the machine needs a fresh passkey. Storage, nodes, accounts and linked folders need an
  admin at a browser on this computer who confirmed with a `localhost` passkey in the last ten
  minutes (`session::require_machine_admin`). The page shows this as *admin mode* and lets you leave it.

## To do, by operating system

Done on every OS: the rules above, and owner-only files for the client's secrets
(`platform::restrict_to_owner` on Windows, mode 600/700 elsewhere).

### Windows (worked on first)
- [x] Node key and sign-in tokens get an ACL for this person only (`platform::win`): the file's owner and
      their account by name, since in an administrator's terminal the owner is the Administrators group.
- [ ] Say in `docs/hosting.md` how to put the store on a BitLocker volume (a USB drive uses
      BitLocker To Go) and how a locked drive looks to `stemma serve` (it must refuse to start, not
      create an empty store; check this).
- [ ] Keep the node key in DPAPI (`CryptProtectData`) or the Credential Manager instead of
      `<data_dir>/node.key`. Needs the owner's go-ahead: it changes where the key lives.
- [ ] The local web UI on `127.0.0.1` is open to every process on the computer; test a second Windows
      user and a service account against it.
- [ ] Store the client's sign-in tokens in the Credential Manager rather than a file.

### macOS
- [x] Write the steps for owning and encrypting the store's volume in `docs/hosting.md`
      ("Own and encrypt the store drive").
- [ ] Do it on the live store: its volume was found (2026-11-24) mounted with ownership ignored
      (`noowners`, "Owners: Disabled" in `diskutil info`), so the 700 on the data directory and the
      600 on `node.key` were not enforced, and it is not encrypted. `stemma serve` now warns about the
      first (`platform::volumes::ignores_ownership`).
- [x] Check the `launchd` agents run as the owner and that logs in `~/Library/Logs` hold no secrets
      (checked 2026-11-24 on the live node: the three agents are per-user LaunchAgents with no
      `UserName`, their processes run as the owner, the logs are mode 600, and a scan for tokens,
      cookies, passwords and bearer headers found none;
      `the_log_names_refusals_by_route_and_never_holds_secrets` covers the server).
- Deferred until releases are signed (owner, 2026-11-24): the node key in the user's login keychain (or a
  Secure Enclave key for the passkey side), and client sign-in tokens in the Keychain rather than a
  file. The Keychain grants access per code signature, and a self-built binary gets a new one on
  every rebuild, so after each `/redeploy` macOS would ask again, and `stemma watch`, running with
  no one at the screen, would wait on that prompt. Until then the owner-only files on an owned,
  encrypted volume are the protection. Moving the node key also takes it out of the data directory
  and its backups, which is a spec change.

### Linux
- [ ] Document LUKS for the store and `systemd` unit hardening (`ProtectHome`, `PrivateTmp`,
      `NoNewPrivileges`).
- [ ] Node key and tokens through the Secret Service (libsecret) where there is one, a 0600 file where
      there is not.
- [ ] Say which of these a headless server without a desktop session can use.

## Decisions waiting for the owner

1. **Move `node.key` off the data drive** (to the OS credential store, or to the boot volume's
   config directory). It changes where an on-disk secret lives, so it is yours to decide. Cost: a node
   restored on a new computer needs its key brought along, or becomes a new node to its peers.
2. **True multi-account browsers** (several sign-ins at once, a switcher like a mail app's). Today a
   browser holds one session; switching is sign out and in, and the sign-in page remembers names.
