//! The command surface. `docs/cli.md` documents it; keep the two together.

use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use std::time::Duration;

const AFTER_HELP: &str = "\
Exit codes: 0 success, 1 internal, 2 usage, 3 not found, 4 denied, 5 conflict, 6 unavailable,
7 insecure connection refused, 8 not configured, 9 unknown outcome (retry with the same --op-id).";

#[derive(Parser)]
#[command(
    name = "war",
    version,
    about = "War Room: shared work for people and their agents"
)]
#[command(after_help = AFTER_HELP, infer_long_args = false, disable_help_subcommand = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    /// Starts the desktop app if omitted.
    #[command(subcommand)]
    pub command: Option<Cmd>,
}

#[derive(Args, Clone)]
#[command(next_help_heading = "Global options")]
pub struct Global {
    /// Structured output on stdout and structured errors on stderr
    #[arg(long, global = true, env = "WAR_JSON", value_parser = clap::builder::FalseyValueParser::new())]
    pub json: bool,
    /// Keychain profile whose identity is used [default: the workspace's, else `default`]
    #[arg(long, global = true, env = "WAR_PROFILE", value_name = "NAME")]
    pub profile: Option<String>,
    /// Server, for example wss://war.example.com
    #[arg(long, global = true, env = "WAR_ENDPOINT", value_name = "URL")]
    pub endpoint: Option<String>,
    /// Workspace ID or local name, instead of the selected one
    #[arg(long, global = true, env = "WAR_WORKSPACE", value_name = "ID")]
    pub workspace: Option<String>,
    /// Operation ID of a change. Repeat a command with the same ID to retry it safely
    #[arg(long, global = true, value_name = "UUID")]
    pub op_id: Option<String>,
    /// Time limit for connecting and for each request, for example 30s
    #[arg(long, global = true, value_name = "DURATION", default_value = "30s", value_parser = duration)]
    pub timeout: Duration,
}

#[derive(Subcommand)]
pub enum Cmd {
    #[command(flatten)]
    Ops(crate::commands::ops::Cmd),
    #[command(flatten)]
    Strategy(crate::commands::strategy::Cmd),
    #[command(flatten)]
    Intel(crate::commands::intel::Cmd),
    /// Create an identity in the OS keychain
    Init {
        /// Create an agent key, to be delegated by a person on another machine
        #[arg(long)]
        agent: bool,
    },
    /// Show, back up, restore or replace the local identity
    Identity {
        #[command(subcommand)]
        action: Option<IdentityCmd>,
    },
    /// Create, choose, export or restore workspaces
    #[command(subcommand)]
    Workspace(WorkspaceCmd),
    /// Invite a person with a private link that works once
    Invite(InviteArgs),
    /// Accept an invitation
    Join(Join),
    /// Manage members and their keys
    #[command(subcommand)]
    Member(MemberCmd),
    /// Manage restricted credentials for your agents
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Show work that needs your attention
    #[command(args_conflicts_with_subcommands = true)]
    Inbox {
        /// Include acknowledged items
        #[arg(long)]
        all: bool,
        /// Most items per page
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Continue after the previous page's next cursor
        #[arg(long, value_name = "CURSOR", conflicts_with = "wait")]
        after: Option<String>,
        /// Stream the entire current inbox and subsequent changes as JSON lines
        #[arg(long)]
        wait: bool,
        /// With --wait, exit after this many item lines
        #[arg(long, short = 'n', requires = "wait", value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        count: Option<u64>,
        #[command(subcommand)]
        action: Option<InboxCmd>,
    },
    /// Summarize the workspace
    Status,
    /// Legacy project operations
    #[command(hide = true)]
    Projects {
        #[command(subcommand)]
        action: Option<ProjectCmd>,
    },
    /// List and filter tasks
    Tasks(Tasks),
    /// Show everything about one task, with the submissions that matter now
    Task {
        /// Task number, ID or War Room link
        task: String,
    },
    /// Copyable link to a task, revision or timeline entry
    Link {
        /// Task number or ID
        target: String,
        #[arg(long, hide = true, conflicts_with_all = ["revision", "entry"])]
        project: bool,
        /// Revision number on this task
        #[arg(long, conflicts_with = "entry")]
        revision: Option<u32>,
        /// Question, comment, attachment, review or submission ID on this task
        #[arg(long)]
        entry: Option<String>,
    },
    /// Show or save one submission revision
    Submission {
        /// Submission ID
        submission: String,
        /// Save the Markdown to a new file
        #[arg(long, short, value_name = "PATH")]
        output: Option<PathBuf>,
    },
    /// Create a task
    Create(Create),
    /// Change the title, description or priority of a task
    Edit(Edit),
    /// Assign a task
    Assign(Assign),
    /// Claim a task, or renew or release your claim
    Claim {
        /// Task number or ID
        task: String,
        #[command(flatten)]
        lease: Lease,
    },
    /// Submit Markdown findings as a new immutable revision
    Submit(Submit),
    /// Request, claim or submit a review
    #[command(subcommand)]
    Review(ReviewCmd),
    /// Ask a question about a task
    Ask(Ask),
    /// Answer a question
    Answer {
        /// Question ID
        question: String,
        #[command(flatten)]
        body: Body,
    },
    /// Withdraw a question that you asked
    Withdraw {
        /// Question ID
        question: String,
    },
    /// Share one file with the workspace on this task (up to 16 MiB)
    Attach {
        /// Task number, ID or task link
        task: String,
        /// A regular file on this computer
        file: PathBuf,
    },
    /// Download a verified attachment to a new file
    Download {
        /// Attachment ID or its War Room entry link
        file: String,
        /// Destination path, never overwritten
        #[arg(short, long, value_name = "PATH")]
        output: PathBuf,
    },
    /// Comment on a task
    Comment {
        /// Task number or ID
        task: String,
        #[command(flatten)]
        body: Body,
    },
    /// Complete a task
    Done {
        /// Task number or ID
        task: String,
        /// Short note about the result
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
        /// Ignore claims, open questions and reviews (creator or administrator)
        #[arg(long)]
        force: bool,
    },
    /// Cancel a task
    Cancel {
        /// Task number or ID
        task: String,
        /// Short note about the reason
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
    },
    /// Reopen a completed, cancelled or submitted task
    Reopen {
        /// Task number or ID
        task: String,
    },
    /// Search the workspace
    Search {
        /// Text to find
        query: String,
        /// Most results to return
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Show recent activity, newest first
    Activity {
        /// Only this task (number or ID)
        #[arg(long)]
        task: Option<String>,
        /// Only this project (ID or name)
        #[arg(long, short, hide = true)]
        project: Option<String>,
        /// Only entries before this sequence number
        #[arg(long, value_name = "SEQ")]
        before: Option<i64>,
        /// Most entries to return
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Stream live events, one JSON document per line
    Watch(Watch),
    /// Check connectivity and the encryption that was really negotiated
    Doctor,
    /// Install the newest signed release bundle from ~/Downloads or $WAR_UPDATE_BUNDLE
    Update {
        /// Verify and report only; change nothing
        #[arg(long)]
        check: bool,
        /// Get the release from the workspace server instead, signed in as a person
        #[arg(long)]
        online: bool,
    },
}

/// Markdown from an argument, a file or stdin.
#[derive(Args)]
pub struct Body {
    /// Markdown text, or - to read stdin
    #[arg(
        value_name = "TEXT",
        required_unless_present = "file",
        conflicts_with = "file"
    )]
    pub text: Option<String>,
    /// Read Markdown from a file, or - for stdin
    #[arg(long, short, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

/// An optional task description.
#[derive(Args)]
pub struct Description {
    /// Description in Markdown, or - to read stdin
    #[arg(long, short, value_name = "TEXT", conflicts_with = "file")]
    pub body: Option<String>,
    /// Read the description from a file, or - for stdin
    #[arg(long, short, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Args)]
pub struct Lease {
    /// Length of the lease, from 1m to 24h [default: 30m]
    #[arg(long = "lease", value_name = "DURATION", value_parser = duration, conflicts_with = "release")]
    pub length: Option<Duration>,
    /// Extend your current claim
    #[arg(long, conflicts_with = "release")]
    pub renew: bool,
    /// Give up your claim
    #[arg(long)]
    pub release: bool,
}

#[derive(Args)]
pub struct Passphrase {
    /// Read the passphrase from a file, - for stdin, or /dev/fd/N. It is never an argument
    #[arg(long, value_name = "PATH")]
    pub passphrase_file: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum IdentityCmd {
    /// Show the public identity and fingerprint
    Show,
    /// List the profiles on this device
    List,
    /// Write an encrypted recovery export
    Export {
        /// New file to create
        #[arg(long, short, value_name = "PATH")]
        output: PathBuf,
        #[command(flatten)]
        passphrase: Passphrase,
    },
    /// Restore an identity from an encrypted export, into a profile without a key
    Restore {
        /// Recovery file, or - for stdin
        input: PathBuf,
        #[command(flatten)]
        passphrase: Passphrase,
    },
    /// Add a replacement or extra device of yours, by the public identity from its `war init`
    Authorize {
        public_identity: String,
        /// Name of the device, shown to members
        #[arg(long, value_name = "NAME")]
        label: String,
        /// Another member who lost their devices (administrators)
        #[arg(long, value_name = "WHO")]
        member: Option<String>,
    },
    /// Replace the key of this profile and keep the membership. Repeat it to finish an interrupted change
    Rotate {
        /// Drop the new key of an unfinished change, if the server still accepts the current one
        #[arg(long)]
        cancel: bool,
    },
    /// Destroy the local private key of this profile, for example after it was revoked
    Delete {
        /// Fingerprint of the key, as a check against naming the wrong profile
        fingerprint: String,
    },
}

#[derive(Subcommand)]
pub enum WorkspaceCmd {
    /// Create a workspace and become its administrator
    Create {
        /// Name of the workspace
        workspace_name: String,
        #[command(flatten)]
        me: Me,
    },
    /// List the workspaces known to this device
    List,
    /// Choose the workspace that commands use
    Select {
        /// Workspace ID or local name
        #[arg(value_name = "WORKSPACE")]
        target: String,
    },
    /// Add a workspace that this identity already belongs to, for example on a new device
    Add {
        /// Workspace ID
        #[arg(value_name = "WORKSPACE_ID")]
        id: String,
    },
    /// Rename the workspace for everyone (administrators)
    Rename {
        #[arg(value_name = "NAME")]
        new_name: String,
    },
    /// Export all workspace content to a file (administrators)
    Export {
        /// New file to create
        #[arg(long, short, value_name = "PATH")]
        output: PathBuf,
    },
    /// Restore an export into a new workspace. Repeat it with the same --op-id to continue
    Restore {
        /// Export file, or - for stdin
        input: PathBuf,
        /// Your member name or ID in the export, if this identity is not in it
        #[arg(long = "as", value_name = "WHO")]
        member: Option<String>,
        /// Name of this device, shown to members
        #[arg(long, value_name = "NAME", default_value = std::env::consts::OS)]
        device: String,
    },
}

#[derive(Args)]
pub struct Me {
    /// Your name, shown to members
    #[arg(long = "as", value_name = "NAME")]
    pub name: String,
    /// Name of this device, shown to members
    #[arg(long, value_name = "NAME", default_value = std::env::consts::OS)]
    pub device: String,
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct InviteArgs {
    #[command(subcommand)]
    pub action: Option<InviteCmd>,
    /// Invite only this public identity, from `war identity`, instead of making a link
    pub public_identity: Option<String>,
    #[arg(long, value_enum, default_value_t = RoleArg::Member)]
    pub role: RoleArg,
    /// Time until the invitation expires, at most 24h for a link and 30d for an identity
    #[arg(long, default_value = "24h", value_parser = duration, value_name = "DURATION")]
    pub expires: Duration,
}

#[derive(Subcommand)]
pub enum InviteCmd {
    /// List pending invitations
    List,
    /// Revoke a pending invitation
    Revoke { invite: String },
}

#[derive(Args)]
pub struct Join {
    /// The invitation link or code, or - to read stdin
    #[arg(required_unless_present = "file", conflicts_with = "file")]
    pub invitation: Option<String>,
    /// Read the invitation from a file
    #[arg(long, short, value_name = "PATH")]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub me: Me,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RoleArg {
    Member,
    Admin,
}

#[derive(Subcommand)]
pub enum MemberCmd {
    /// List members and their keys
    List,
    /// Rename yourself, or anyone as an administrator
    Rename {
        /// Member name, ID or `me`
        member: String,
        new_name: String,
    },
    /// Change a member's role (administrators)
    Role {
        /// Member name or ID
        member: String,
        #[arg(value_enum)]
        role: RoleArg,
    },
    /// Revoke a member with all keys and agents, and close their connections
    Revoke {
        /// Member name or ID
        member: String,
    },
    /// Revoke one key, for example of a lost device, and close its connections
    RevokeKey {
        /// Key fingerprint from `war member list`
        fingerprint: String,
    },
    /// Replace one key and keep everything that belongs to it
    ReplaceKey {
        /// Key fingerprint from `war member list`
        fingerprint: String,
        /// The new public identity
        public_identity: String,
    },
}

#[derive(Args, Clone)]
pub struct Grant {
    /// What the agent may do; repeat or separate with commas [default: everything an agent can do]
    #[arg(long = "can", value_enum, value_delimiter = ',')]
    pub capabilities: Vec<CapabilityArg>,
    /// Time until the credential expires, for example 30d [default: never]
    #[arg(long, value_parser = duration, value_name = "DURATION")]
    pub expires: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CapabilityArg {
    /// Create, edit, assign and cancel tasks
    Create,
    /// Claim, submit, request reviews, complete and reopen
    Work,
    /// Claim and submit reviews
    Review,
    /// Ask, answer and comment
    Discuss,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Runner {
    Codex,
    Claude,
    Gemini,
}

#[derive(Args)]
pub struct Wake {
    /// Find this delegated key locally instead of specifying --profile (requires --endpoint)
    #[arg(long, value_name = "FINGERPRINT")]
    pub id: Option<String>,
    /// Start this local runner in the current directory. Its normal permissions apply
    #[arg(value_enum, required_unless_present_any = ["exec", "dry_run"], conflicts_with = "exec")]
    pub runner: Option<Runner>,
    /// Absolute path to a trusted local runner. Receives one prompt argument, without a shell
    #[arg(long, value_name = "PATH")]
    pub exec: Option<PathBuf>,
    /// Also process pending direct requests from before startup
    #[arg(long)]
    pub existing: bool,
    /// Exit when the first run finishes
    #[arg(long, conflicts_with = "dry_run")]
    pub once: bool,
    /// List current direct requests and exit without starting a process or recording them
    #[arg(long, conflicts_with = "existing")]
    pub dry_run: bool,
}

#[derive(Subcommand)]
pub enum AgentCmd {
    #[command(flatten)]
    Ops(crate::commands::ops::AgentCmd),
    #[command(flatten)]
    Runtime(crate::commands::runtime::AgentCmd),
    /// Add one or more local agents to a named workspace using its signed-in owner
    #[command(
        after_help = "Example: war agent add claude codex gemini --workspace Studio. Reuses local agent keys and verifies each connection. Already connected agents keep their existing access."
    )]
    Add {
        /// Local agent profiles, for example claude, codex or gemini
        #[arg(required = true, num_args = 1..)]
        profiles: Vec<String>,
        /// Fail before granting access if any named agent key is missing on this machine
        #[arg(long)]
        existing_only: bool,
        #[command(flatten)]
        grant: Grant,
    },
    /// Authorize one remote agent. The private prompt is valid for ten minutes
    Invite {
        /// Pin the suggested profile on the agent machine
        #[arg(long)]
        agent_profile: Option<String>,
        #[command(flatten)]
        grant: Grant,
    },
    /// Join as an agent with a private setup code on stdin. Uses only the named agent profile
    Connect,
    /// Listen for direct work and run one local agent at a time until Ctrl-C (JSON lines)
    #[command(
        after_help = "Requires --workspace ID and an explicit --profile NAME or --id FINGERPRINT with --endpoint. Start in a trusted checkout. Each run can use model credits. Only new direct requests run unless --existing is set."
    )]
    Wake(Wake),
    /// Print instructions to paste into an agent. Does not create keys or grant access
    Prompt {
        /// Agent's own profile, independent of your --profile [default: a fresh name]
        #[arg(long, value_name = "NAME", conflicts_with = "existing")]
        agent_profile: Option<String>,
        /// Reconnect one of your existing agents by name or fingerprint
        #[arg(long = "for", value_name = "AGENT")]
        existing: Option<String>,
    },
    /// Resume a paused operator, or reconnect an existing agent with --id
    Resume {
        /// Agent whose dispatch should resume
        #[arg(required_unless_present = "id", conflicts_with = "id")]
        agent: Option<String>,
        /// Exact fingerprint from the owner's reconnect prompt
        #[arg(long, value_name = "FINGERPRINT")]
        id: Option<String>,
    },
    /// Print the bundled agent instructions, including task, review and retry examples
    Guide,
    /// Create an agent key in its own keychain profile and delegate access to it
    Create {
        /// Profile name, also the agent's name in the workspace
        name: String,
        #[command(flatten)]
        grant: Grant,
    },
    /// Delegate access to an agent key that was created on another machine
    Delegate {
        /// Public identity from `war init --agent`
        public_identity: String,
        /// The agent's name in the workspace
        #[arg(long)]
        name: String,
        #[command(flatten)]
        grant: Grant,
    },
    /// Change the name, capabilities or expiry of an agent. What is not given stays as it is
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Update {
        /// Agent name or fingerprint
        agent: String,
        /// New name
        #[arg(long, group = "change")]
        name: Option<String>,
        /// What the agent may do from now on; repeat or separate with commas
        #[arg(long, value_enum, value_delimiter = ',', group = "change")]
        can: Vec<CapabilityArg>,
        /// New time until the credential expires, for example 30d
        #[arg(long, value_parser = duration, value_name = "DURATION", group = "change")]
        expires: Option<Duration>,
        /// Let the credential work until it is revoked
        #[arg(long, group = "change", conflicts_with = "expires")]
        no_expiry: bool,
    },
    /// List agents
    List,
    /// Replace the key of an agent profile on this device
    Rotate {
        /// Profile name
        name: String,
    },
    /// Revoke an agent and close its connections
    Revoke {
        /// Agent name or fingerprint
        agent: String,
    },
}

#[derive(Subcommand)]
pub enum InboxCmd {
    /// Acknowledge items. Results and answers then leave the inbox; the rest leaves when it is handled
    Ack {
        /// Item IDs
        #[arg(required = true, value_name = "ITEM")]
        items: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// List projects
    List {
        /// Include archived projects
        #[arg(long)]
        all: bool,
    },
    /// Create a project
    Create {
        #[arg(value_name = "NAME")]
        project_name: String,
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Change the name or description of a project
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Edit {
        /// Project ID or name
        project: String,
        #[arg(long, group = "change")]
        name: Option<String>,
        #[arg(long, group = "change")]
        description: Option<String>,
    },
    /// Archive a project
    Archive {
        /// Project ID or name
        project: String,
        /// Bring it back instead
        #[arg(long)]
        undo: bool,
    },
}

#[derive(Args)]
pub struct Tasks {
    /// Only tasks in this objective (e.g. O3)
    #[arg(
        long,
        short = 'o',
        value_name = "OBJECTIVE",
        conflicts_with = "project"
    )]
    pub objective: Option<String>,
    /// Only this project (ID or name)
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Only these states; repeat or separate with commas
    #[arg(long, short, value_enum, value_delimiter = ',')]
    pub status: Vec<StatusArg>,
    /// Only tasks assigned to this participant (name, ID or `me`)
    #[arg(long, short, value_name = "WHO", conflicts_with = "mine")]
    pub assignee: Option<String>,
    /// Only tasks assigned to you
    #[arg(long)]
    pub mine: bool,
    /// Only tasks that contain this text
    #[arg(long, short, value_name = "TEXT")]
    pub query: Option<String>,
    /// Most tasks to return
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// Only tasks with a lower number, to read the next page
    #[arg(long, value_name = "NUMBER")]
    pub before: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StatusArg {
    Open,
    InProgress,
    InReview,
    Done,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PriorityArg {
    Low,
    Normal,
    High,
    Urgent,
}

#[derive(Args)]
pub struct Create {
    pub title: String,
    /// Put this task on an objective's tree (O2 or its ID)
    #[arg(
        long,
        short = 'o',
        value_name = "OBJECTIVE",
        conflicts_with = "project"
    )]
    pub objective: Option<String>,
    /// Wait for another task (#12) or objective (O3). Repeat for each prerequisite
    #[arg(long, value_name = "WORK")]
    pub after: Vec<String>,
    /// Legacy grouping for older workspaces
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Participant name, ID or `me`
    #[arg(long, short, value_name = "WHO")]
    pub assignee: Option<String>,
    #[arg(long, value_enum, default_value_t = PriorityArg::Normal)]
    pub priority: PriorityArg,
    /// Kind of work for routing rules, such as engineering. Never guessed
    #[arg(long, value_name = "TYPE", value_parser = work_type)]
    pub work_type: Option<String>,
    #[command(flatten)]
    pub description: Description,
}

#[derive(Args)]
#[command(group = clap::ArgGroup::new("change").multiple(true).args(["title", "body", "file", "priority"]))]
#[command(group = clap::ArgGroup::new("place").args(["project", "no_project"]).conflicts_with("change"))]
pub struct Edit {
    /// Task number or ID
    pub task: String,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long, value_enum)]
    pub priority: Option<PriorityArg>,
    #[command(flatten)]
    pub description: Description,
    /// Move the task to this project (ID or name). Not together with other changes
    #[arg(long, short, hide = true)]
    pub project: Option<String>,
    /// Move the task out of its project
    #[arg(long, hide = true)]
    pub no_project: bool,
}

#[derive(Args)]
pub struct Assign {
    /// Task number or ID
    pub task: String,
    /// Participant name, ID or `me`
    #[arg(required_unless_present = "none", conflicts_with = "none")]
    pub who: Option<String>,
    /// Remove the assignment
    #[arg(long)]
    pub none: bool,
    /// Kind of work for routing rules, such as engineering [default: stays as it is]
    #[arg(long, value_name = "TYPE", value_parser = work_type)]
    pub work_type: Option<String>,
    /// Remove the work type
    #[arg(long, conflicts_with = "work_type")]
    pub no_work_type: bool,
}

#[derive(Args)]
pub struct Submit {
    /// Task number or ID
    pub task: String,
    #[command(flatten)]
    pub body: Body,
    /// Title of this revision [default: the task title]
    #[arg(
        long,
        value_name = "TEXT",
        default_value = "",
        hide_default_value = true
    )]
    pub title: String,
    /// Claim ID to submit under [default: your current claim]
    #[arg(long, value_name = "ID")]
    pub claim: Option<String>,
    /// Also request a review from this participant, or `anyone`; repeat for several reviewers
    #[arg(long, value_name = "WHO")]
    pub reviewer: Vec<String>,
}

#[derive(Subcommand)]
pub enum ReviewCmd {
    /// Ask for independent reviews of the latest submission
    Request {
        /// Task number or ID
        task: String,
        /// Participant name or ID, or `anyone`; repeat for several reviewers
        #[arg(long, value_name = "WHO", default_value = "anyone")]
        reviewer: Vec<String>,
        /// Review this submission instead of the latest
        #[arg(long, value_name = "ID")]
        submission: Option<String>,
        /// What the reviewer should check
        #[arg(long, value_name = "TEXT", default_value = "")]
        instructions: String,
    },
    /// Claim a requested review, or renew or release your claim
    Claim {
        /// Review ID
        review: String,
        #[command(flatten)]
        lease: Lease,
    },
    /// Submit the outcome of a review
    Submit {
        /// Review ID
        review: String,
        #[arg(long, value_enum)]
        verdict: VerdictArg,
        #[command(flatten)]
        body: Body,
        /// Claim ID to submit under
        #[arg(long, value_name = "ID")]
        claim: Option<String>,
    },
    /// Withdraw a review request
    Withdraw {
        /// Review ID
        review: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VerdictArg {
    Approve,
    /// Something must be corrected
    Changes,
    Comment,
}

#[derive(Args)]
pub struct Ask {
    /// Task number or ID
    pub task: String,
    #[command(flatten)]
    pub body: Body,
    /// Participant name or ID [default: the task's creator, or its assignee if you created it]
    #[arg(long, value_name = "WHO")]
    pub to: Option<String>,
    /// The task cannot continue without an answer
    #[arg(long)]
    pub blocking: bool,
    /// Submission ID that the question is about
    #[arg(long, value_name = "ID")]
    pub submission: Option<String>,
}

#[derive(Args)]
pub struct Watch {
    /// Continue after this sequence number, without a gap [default: only new events]
    #[arg(long, value_name = "SEQ")]
    pub since: Option<i64>,
    /// Only events about this task (number or ID)
    #[arg(long, value_name = "TASK")]
    pub task: Option<String>,
    /// Only these kinds, for example work_submitted; repeat or separate with commas
    #[arg(long, value_delimiter = ',')]
    pub kind: Vec<String>,
    /// Exit after this many events
    #[arg(long, short = 'n', value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub count: Option<u64>,
}

/// `90`, `90s`, `30m`, `24h` or `7d`.
pub(crate) fn work_type(value: &str) -> Result<String, String> {
    if war_core::ops::is_slug(value) {
        Ok(value.to_owned())
    } else {
        Err("use up to 32 lowercase letters, digits and dashes, for example engineering".into())
    }
}

pub(crate) fn duration(value: &str) -> Result<Duration, String> {
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let scale = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err("use a number with s, m, h or d, for example 30m".into()),
    };
    match number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
    {
        Some(seconds @ 1..) => Ok(Duration::from_secs(seconds)),
        _ => Err("use a positive number, for example 30m".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tree_is_valid() {
        <Cli as clap::CommandFactory>::command().debug_assert();
    }

    #[test]
    fn durations() {
        assert_eq!(duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("7d"), Ok(Duration::from_secs(604_800)));
        for bad in [
            "",
            "0",
            "m",
            "-1s",
            "1w",
            "99999999999999999999h",
            "18446744073709551615d",
        ] {
            assert!(duration(bad).is_err(), "{bad}");
        }
    }
}
