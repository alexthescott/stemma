export type Access = 'owner' | 'editor' | 'viewer';
export type Role = 'admin' | 'member';

/** `GET /api/local/setup/places`. */
export interface SetupPlace {
  name: string;
  path: string;
  total_bytes: number;
  free_bytes: number;
  fs: string | null;
  internal: boolean;
  problem: string | null;
}

/** `GET /api/local/play/check`. */
export interface LocalPlayCheck { found: boolean; reason?: 'not-linked' | 'missing' | 'different'; synced_here?: boolean }
/** `GET /api/local/present`: the content hashes this computer's folders hold for the project. */
export interface LocalPresent { linked: boolean; hashes: string[]; unsure: string[] }
/** `GET /api/instance`. */
export interface Instance { kind: 'host' | 'client' | 'remote'; store: boolean; local_folders: boolean; node?: string }
/** `GET/POST /api/reach`. */
export type ReachMode = 'local' | 'tailnet' | 'public';
export interface ReachState {
  role: 'client' | 'host'; mode: ReachMode; chosen: boolean; port: number; public_url: string | null;
  tailscale: { installed: boolean; running: boolean; url: string | null; serving: boolean };
  public_urls: string[]; addresses: string[];
  /** Whether the new address leads back to this node; null when there was none to check. */
  reaches?: boolean | null;
}
/** `POST /api/update-check`. */
/** `download`: the package for this computer, a github.com address the person opens themselves. */
export interface UpdateCheck { current: string; latest: string; newer: boolean; page: string; notes?: string; download?: { name: string; url: string } | null }
/** `GET /api/status`. */
/** `source`: the repository this build comes from; `license`: its SPDX id. */
export interface ServerStatus { version: string; source?: string; license?: string; ffmpeg: boolean; ffprobe: boolean }
/** `admin_mode_secs`: how long this browser may still change the machine without another passkey check. */
export interface SignedIn { user: string; role: Role; csrf?: string; id?: number | string | null; admin_mode_secs?: number }
/** `GET /api/signin/homes`. */
export interface SigninHome { name: string; node: string }

/** `GET /api/webauthn/available`: passkeys can work at this address; someone has one for it. */
export interface PasskeyAvailable { enabled: boolean; registered: boolean }
/** A passkey ceremony the server has started: echo `state_id` back with the browser's answer. */
export interface PasskeyStart { state_id: string; options: { publicKey: any } }
/** `POST /api/nodes/key-export`: the locked key file's text, and the name to save it under. */
export interface KeyExport { name: string; file: string }
export interface NodeInviteCode { code: string; expires_in_secs: number; fingerprint: string }
export interface UploadPart { skipped?: boolean; part: number; offset: number }
export interface UploadOffset { offset: number }
export interface SavedEdit { line: string }

export interface LineCopy { peer?: string | null; line?: string; local?: string; state: string }
export interface ProjectLine {
  name: string;
  head?: string | null;
  remote?: LineCopy | null;
  /** Another line whose history includes this line's head (it was merged there). */
  merged_into?: string | null;
  /** Versions on this line that no other line has. */
  only_here?: number;
}
export interface DeletedLine {
  name: string;
  head?: string | null;
  deleted_at: number;
  deleted_by: string;
  seconds_left: number;
  only_here: number;
  merged_into?: string | null;
}

export interface Project {
  name: string;
  lines: ProjectLine[];
  access: Access;
  cover?: string | null;
  owners?: string[];
  member_count?: number;
  deleted_lines?: number;
  /** The seed of its generated picture (`/api/projects` only); see chladni.ts. */
  plate?: number;
  /** Which of the signed-in person's own folders it sits in (`/api/projects` only). */
  folder?: number | null;
}
/** One of the signed-in person's own folders on the project list; nobody else sees it. */
export interface ProjectFolder { id: number; name: string }
export interface ArchivedProject { name: string; access: Access; archived_at: number }

export interface SnapshotSignature { state: string; peer?: string; fingerprint?: string }
export interface Snapshot {
  id: string;
  message: string;
  author: string;
  timestamp: number;
  parents: string[];
  signature?: SnapshotSignature | null;
}
export interface ProjectLog { snapshots: Snapshot[] }

export interface TreeEntry { path: string; size: number; file_hash: string; kind: string; executable?: boolean }
/** `/api/projects/{p}/dates`: per path [added, changed, changed by], Unix seconds. */
export interface PathDatesReply { snapshot: string; dates: Record<string, [number, number, string]> }
export interface VersionTree { snapshot: string; entries: TreeEntry[]; dirs?: string[] }

export interface AudioTags { title?: string; artist?: string; album?: string; track?: unknown; disc?: unknown }
export interface AudioProbe {
  codec?: string;
  sample_rate?: number;
  bits_per_sample?: number;
  channels?: number;
  bit_rate?: number;
  tags?: AudioTags;
}
export interface ConversionStatus {
  id: string;
  name: string;
  format: string;
  state: 'queued' | 'running' | 'done' | 'failed';
  progress: number;
  size?: number;
  error?: string;
}
export interface Waveform { peaks: number[]; duration: number }

export interface FileNote { id: string; text: string; author: string; at: number; mine?: boolean; at_ms?: number | null; parent?: string | null }
export interface FileMetaData {
  labels: Record<string, { color: string }>;
  notes: Record<string, FileNote[]>;
  favorites: string[];
  listens: Record<string, number>;
  colors: string[];
  can_label: boolean;
  is_owner: boolean;
  max_note_chars: number;
}

export interface UploadSummary {
  added: number;
  modified: number;
  removed: number;
  unchanged: number;
  skipped: number;
  files: number;
  can_commit: boolean;
  stripped_root?: string | null;
  examples: { added: string[]; modified: string[]; removed: string[] };
  warnings: string[];
  problems: string[];
}

export interface ProjectRef { name: string }
export interface PeerActivity { kind: string; project: string; at: number }
export interface Peer {
  name: string;
  fingerprint: string;
  /** Its ML-DSA key is pinned here: requests and sign-ins from it are checked post-quantum. */
  post_quantum?: boolean;
  url?: string | null;
  last_seen?: number | null;
  /** This node's admin lets the node sign its people in here. */
  signin_allowed?: boolean;
  /** 'same': both nodes are one person's own; 'other': two people's. */
  kind?: 'same' | 'other';
  /** The admin's cloning switch; null is the default for the kind. */
  cloning?: boolean | null;
  /** Whether project admins may let this node clone projects (the switch, or its default). */
  cloning_allowed?: boolean;
  activity: PeerActivity[];
  may_read: ProjectRef[];
  may_push: ProjectRef[];
}
/** A new project a running fetch is bringing in; it becomes a real project when every file has arrived. */
export interface ArrivingProject { name: string; peer: string; state: 'receiving' | 'waiting'; done?: number; total?: number }
export interface ThisNode { name: string; fingerprint: string; data_dir?: string }
export interface NodesOverview { node: ThisNode; peers: Peer[]; projects: string[] }
export interface PeerRemote { reachable: boolean; error?: string; may_fetch?: ProjectRef[]; may_push?: ProjectRef[] }

export interface CheckedLine { line: string; change: string }
/** `picture_differs`: a fetch would replace this node's picture of the project with a different one. */
export interface CheckedProject { project: string; new_project?: boolean; snapshots: number; est_bytes: number; lines: CheckedLine[]; picture_differs?: boolean; nothing_of_its_own?: boolean }
export interface CheckResult { projects?: CheckedProject[]; room?: number | null }
export interface FetchedProject { project: string; snapshots: number; bytes: number; picture?: 'same' | 'kept' | 'replaced' }
export interface PushPreview { snapshots: unknown[]; chunks: number; est_bytes: number; room?: number | null }
export interface NodeJob {
  state: string;
  error?: string;
  result?: any;
}

export interface MergeSide { size: number }
export interface MergeConflict { path: string; ours?: MergeSide | null; theirs?: MergeSide | null }
export interface MergeChange { path: string; kind: 'added' | 'modified' | 'deleted' }
export interface MergePreview { state: string; auto: MergeChange[]; conflicts: MergeConflict[]; base?: string | null; ours?: string | null; theirs?: string }
export interface MergeResult { snapshot: string; fast_forward: boolean; previous?: string | null }

export type Reach = 'internet' | 'tailnet' | 'lan' | 'this-computer';
export interface NodeAddress { url: string; reach: Reach }
/** `POST /api/me/name`. */
export interface Renamed { ok: true; name: string }
/** `addresses`: widest reach first. */
export interface Invite { user: string; token: string; expires_at: number; addresses?: NodeAddress[] }
export interface ProjectMember { user: string; access: Access; pending?: boolean; creator?: boolean }

export interface PurgePlan {
  files_matched: number;
  bytes_matched: number;
  bytes_freed: number;
  versions_containing: number;
  versions_rewritten: number;
  live_in_lines: string[];
  held_by_other_projects: number;
  held_by_mirror_lines: string[];
}

export interface StoreStatus {
  bytes: number;
  limit_bytes?: number | null;
  drive_total_bytes?: number | null;
  drive_free_bytes: number;
  free_floor_bytes: number;
  unreferenced_bytes: number;
}
export interface ProjectStorage { name: string; total_bytes: number; unique_bytes: number; shared_bytes: number }
export interface PreviewKindTotal { kind: string; files: number; bytes: number; enabled: boolean }
export interface PreviewCache { files: number; bytes: number; kinds: PreviewKindTotal[]; building: number; prebuild: boolean; enabled: boolean }
export interface StorageReport { projects: ProjectStorage[]; store?: StoreStatus | null }

/** `home`: the node that signs this person in, for an account another node vouches for. */
export interface AccountRow { name: string; role: Role; pending?: boolean; created_at: number; home?: string | null }
/** `algorithm`: what the authenticator signs with (ES256, EdDSA, RSA...); all classical today. */
export interface PasskeyRow { id: string; name: string; created_at: number; last_used?: number | null; algorithm?: string | null }
export interface DeviceToken { id: string; name: string; current?: boolean; last_used?: number | null; expires_at: number }

export type ChangeKind = 'added' | 'modified' | 'deleted';
export interface ChangedFile { path: string; kind: ChangeKind }
export interface NodeVersion { message?: string; author: string; timestamp: number }
export interface PlanConflict { path: string; kind: string }
/** `from`: copied from that name in the folder (a move), not downloaded. `moved`: a delete whose bytes live on under a new name. */
export interface PlanItem { path: string; op: string; size?: number | null; from?: string; moved?: boolean }
export interface FolderPlan { conflicts: PlanConflict[]; apply: PlanItem[]; mine_only: ChangedFile[] }
export interface FolderStash { files: number; removed?: number; taken_at: number }
export interface Interrupted {
  direction: 'down' | 'up';
  error: string;
  at: number;
  files_done: number;
  files_total: number;
  bytes_done: number;
  bytes_total: number;
}
export interface FolderDetail {
  dir: string;
  state: string;
  project: string;
  line: string;
  server: string;
  detail?: string;
  base?: string | null;
  mine: ChangedFile[];
  /** Empty folders gained and lost here since the last match. */
  folders?: { added: string[]; removed: string[] };
  theirs: NodeVersion[];
  plan?: FolderPlan | null;
  stash?: FolderStash | null;
  interrupted?: Interrupted | null;
  merged_into?: string | null;
}
export interface FolderSummary {
  dir: string;
  state: string;
  project: string;
  line: string;
  mine: number;
  behind: number;
  detail?: string;
  stash?: unknown;
  last_synced_at?: number | null;
  interrupted?: Interrupted | null;
  merged_into?: string | null;
}
/** `state`: `signed_in`, `sign_in_again` (the node refused this device's token, e.g. the password
 *  changed there), `unreachable`, or `error`. `addresses` are the other addresses of the same node. */
export interface LocalRemote { server: string; user: string; device: string; scope: string; error?: string; state?: string; addresses?: string[] }
export interface NotFollowed { project: string; suggested_dir: string }
export interface LocalOverview {
  folders: FolderSummary[];
  remotes: LocalRemote[];
  not_following: NotFollowed[];
  /** Settings files on this computer that could not be read, so the lists above may be short. */
  unreadable: string[];
  mode: string;
  checked_at?: number | null;
}
/** One thing the safe-moves batch would do (`POST /api/local/batch/plan`), and what it did. */
export interface BatchMove { dir: string; project: string; kind: 'push' | 'bring_in'; count: number }
export interface BatchPlan { moves: BatchMove[]; skipped: { dir: string; project: string; reason: string }[] }
export interface BatchRun { results: { dir: string; project: string; kind: string; ok: boolean; error?: string }[] }
export interface TransferProgress {
  files_total: number;
  files_done: number;
  bytes_total: number;
  bytes_done: number;
  /** How much of bytes_done an earlier run moved; it is not speed. */
  bytes_resumed: number;
  current?: string;
  finished: string[];
}
export interface LocalJob { status: string; error?: string; resume_dir?: string | null; progress: TransferProgress }
export interface ActivityJob { job: string; project: string; folder: string; progress: TransferProgress }
/** A transfer another process runs, as it writes it (src/client/progress.rs). */
export interface LiveTransfer {
  direction: 'up' | 'down'; files_done: number; files_total: number; bytes_done: number; bytes_total: number;
  current: string; speed_bps: number; eta_secs: number | null;
}
/** A folder some process is syncing: `first` when it has never synced (a first upload or bring-in). */
export interface ActivityBusy {
  project: string; folder: string; first?: boolean; transfer?: LiveTransfer | null;
  /** Who runs it: what it is doing, the program (`stemma sync`, `stemma serve`, …), since when (unix s). */
  by?: { what: string; process: string; started: number } | null;
}
export interface LocalActivity { jobs: ActivityJob[]; busy: ActivityBusy[] }
export interface CompareFile { path: string; status: 'same' | 'node_only' | 'local_only' | 'differs' }
/** `drives`: every drive letter on Windows, where nothing is above `C:\\`; empty elsewhere. */
export interface FolderBrowse { path: string; parent?: string | null; home: string; dirs: string[]; drives?: string[] }
/** 409 from a folder's sync routes when another sync of it is running: nothing failed, it is not this one's turn. */
export interface FolderBusy {
  busy: true; error: string;
  /** What the running sync is doing ("applying a plan"), the program running it, since when (unix s). */
  what: string | null; by: string | null; started: number | null;
}
/** `download_bytes`: what has to come from the node (null when putting a stash back). */
/** Empty folders a plan makes and removes (docs/sync-model.md, "Empty folders"). */
export interface PlanFolders { made: string[]; removed: string[] }
export interface ApplyPlan { items: PlanItem[]; conflicts: PlanConflict[]; unresolved: string[]; download_bytes?: number | null; folders?: PlanFolders }
export interface ApplyDone {
  folders?: PlanFolders;
  /** `moved`: of those added or replaced, files copied from elsewhere in the folder (moved or renamed), not downloaded. */
  applied: { added: number; replaced: number; deleted: number; kept: number; moved: number; bytes: number };
  trash?: string | null;
}
export interface LocalNode { server: string; user: string; rank: number; reachable: boolean; in_use?: boolean }

export interface HeldRemoval { id: number; kind: 'line_deleted' | 'history_rewritten' | 'unshared'; line: string | null; old_head: string | null; new_head: string | null; seen_at: number }
export interface HeldNode {
  name: string; kind: 'same' | 'other'; cloning_allowed: boolean; may_read: boolean; may_push: boolean; has_copy: boolean;
  lines: { mirror: string; line: string; state: string }[]; activity: { kind: string; at: number }[]; removals: HeldRemoval[];
}
/** `GET /api/projects/{project}/nodes`: the paired nodes that have to do with a project. */
export interface HeldNodes { you: string; nodes: HeldNode[] }
