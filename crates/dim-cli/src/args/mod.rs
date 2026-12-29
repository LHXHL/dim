pub(crate) mod permission;

use crate::{Result, commands::export::Format};
use dim_agent_types::PermissionPreset;
use std::path::{Path, PathBuf};

pub(crate) const SERVER_REQUIREMENT: &str = "--server must name a standalone dim-app-server binary";

pub const HELP: &str = r#"dimcode [OPTIONS]

Pure Rust scrollback client. With redirected stdin, run one prompt and exit.

Commands:
  update [--drain-timeout SECONDS] [--no-wait]
                                  Install the latest version on this channel
  tui [-p TEXT] [--image PATH ...]
                                  Open the interactive scrollback client;
                                  -p sends TEXT as its first message
  acp [--agent ID] [--protocol v1|auto]
                                  Serve ACP over stdin/stdout (default v1)
                                  auto lets clients request v1 or v2 (preview)
                                  Remove --protocol auto and reconnect for v1 only
  exec [-p TEXT] [--image PATH ...] [--json] [--permission PRESET]
                                  Run text and/or local images and exit
  exec resume SESSION_ID [-p TEXT] [--image PATH ...] [--json]

  session export SESSION_ID --format markdown|json [--output PATH]
  session rename SESSION TITLE    Set the manual title; --clear removes it
  session delete SESSION          Permanently delete a Session
  session cleanup (--older-than DURATION | --keep N) [--yes]
                                  Show the Sessions that will go, then
                                  delete them after confirmation
  worktree list                   List the managed worktrees under the
                                  product home; a row names TASK_ID, ROOT,
                                  BRANCH, HEAD, CHANGED, UNTRACKED,
                                  LAST USED, SESSIONS and STATE
  worktree remove TASK_ID [--force]
                                  Remove one managed worktree and its
                                  record; --force removes uncommitted or
                                  untracked content too
  worktree prune (--older-than DURATION | --keep N) [--yes] [--force]
                                  Show the unused worktrees that will go
                                  and why the rest stay, then remove them
                                  after confirmation; --json prints the
                                  preview, and with --yes the applied reply
  export SESSION_ID [--output PATH] [--database PATH]
                                  Write a Session's whole Timeline as JSONL;
                                  it holds prompts, code and tool output.
                                  --database defaults to the home's
                                  rust/dimcode.sqlite

  login [PROVIDER] [--directory URL] [--device] [--redirect-uri URI]
                                  Sign in to a Provider the daemon describes;
                                  without PROVIDER, list the accounts
                                  it describes
  account PROVIDER                Show non-secret account status
  logout PROVIDER                 Sign out of an account provider
  models PROVIDER [--refresh | --clear-preferences MODEL
                  | --set-limits MODEL --context-window N --max-output-tokens N
                  | --set-missing-limits --context-window N
                    --max-output-tokens N]
                                  List a Provider's models; --refresh reloads
                                  the area's list
  models PROVIDER enable|disable|remove|inspect MODEL
                                  Enable or disable one model, remove it,
                                  or print its descriptor
  models PROVIDER edit MODEL      Edit the model's fields in the editor
  models PROVIDER set MODEL PATH  Write the model's fields from PATH,
                                  or from stdin for -
  models PROVIDER add PATH        Create a model from PATH, or from stdin
                                  for -

  mcp list                        List MCP servers and their enablement
  mcp login ID [--no-browser] [--client-secret]
                                  Sign in; secrets use hidden terminal input
  mcp logout ID                   Sign out and report token revocation
  mcp enable ID                   Enable an MCP server shown by mcp list
  mcp disable ID                  Disable it; an unlisted ID withdraws only
                                  this workspace's stored enablement
  mcp add PATH                    Create an entry from PATH, or from stdin for -
  mcp import PATH [--yes]         Preview a standard mcpServers document; with
                                  --yes, import the entries the flags select:
                                  --replace ID, --rename OLD=NEW and --only ID.
                                  --source user|project picks the writable
                                  source (default: user)
  mcp import --from ID [--yes]    The same preview and import from one known
                                  store of another local client
  mcp import --discover [--cwd DIR]
                                  List those stores with their states; no
                                  value is printed
  mcp edit ID                     Edit an entry's patch in the editor
  mcp set ID PATH                 Write an entry's patch from PATH,
                                  or from stdin for -
  mcp remove ID                   Delete an entry
  mcp test ID                     Probe a stored entry and list its tools
  mcp inspect ID                  Show an entry's effective configuration
  mcp disconnect ID               Close an entry's live connections
  mcp ... ID [--source SOURCE]    Every mcp command that names one stored
                                  entry takes it: user, project or plugin, as
                                  mcp list prints it; an ID more than one
                                  source lists needs it

  skills list                     List Skills, their sources and states
  skills enable|disable ID        Turn one Skill on or off
  skills reload                   Rescan this workspace's Skills
  hooks list                      List hook handlers, their sources and states
  hooks enable                    Run this workspace's .dimcode/hooks.json
  hooks disable                   Stop running this workspace's hooks
  hooks edit                      Edit the user's hook document
  hooks set PATH                  Write the user's hook document from PATH,
                                  or from stdin for -
  prompt                          List the built-in prompt overrides
  prompt show NAME                Print one override (base, summary, skills)
  prompt edit NAME                Edit one override in the editor; an
                                  empty draft writes nothing
  prompt set NAME PATH            Write one override from PATH, or stdin for -
  prompt reset NAME               Remove one override

  settings list                   List the declared settings documents and
                                  whether each diverges from its defaults
  settings get SOURCE             Print one settings document
  settings edit SOURCE            Edit one settings document in the editor
  settings set SOURCE PATH        Write one settings document from PATH,
                                  or from stdin for -
  settings reset SOURCE           Write one settings document back to its
                                  defaults
  dimcode settings manages server-shared configuration; <home>/config.json
  holds dimcode-TUI visual preferences only

  env list [--json]               List local and connected remote execution
                                  environments
  env connect NAME [--template T] [--timeout SECONDS] [--remote-root PATH]
                   [--endpoint-binary PATH] [--remote-binary-path PATH]
                   [--ready-timeout SECONDS] [--json]
                                  Start and mount an E2B sandbox environment
  env disconnect NAME [--json]    Disconnect and terminate an E2B environment
  env expose [status|on [NAME]|off] [--json]
                                  Toggle exposing this machine as a remote
                                  execution environment over Remote Access
  env share list [--json]         List paired Remote Access computers and
                                  mounted shared environments
  env share connect ADDRESS [--name TARGET] [--identity ID] [--json]
                                  Mount a paired computer as an execution
                                  environment (reusing Remote Access auth)
  env share disconnect TARGET [--json]
                                  Unmount a paired computer environment
  env link list [--json]          List configured rutis-network links and Go
                                  link plugins
  env link install PLUGIN [--force] [--release-url URL] [--json]
                                  Download and verify a rutis-network Go link
                                  plugin binary into link-plugins
  env link add ID PLUGIN [--config JSON | --config-file PATH |
               --address URL --token-file PATH --ca PATH --cert PATH --key PATH]
               [--disabled] [--no-install] [--release-url URL] [--json]
                                  Configure a rutis-network link row (auto-
                                  installing the Go plugin unless --no-install)
  env link remove ID [--json]     Remove a configured rutis-network link row

  scheduled list                  List scheduled jobs, their windows and
                                  last runs
  scheduled enable|disable ID     Pause or resume one job
  scheduled edit ID               Edit a job document in the editor
  scheduled set ID PATH           Write a job document from PATH,
                                  or from stdin for -
  scheduled add PATH              Create a job from PATH, or from stdin for -
  scheduled remove ID             Delete a job
  scheduled run ID                Run a job now
  scheduled history ID            List a job's recent runs
  permissions list                List the user's command rules
  permissions add PATH            Add one rule from PATH, or from stdin for -
  permissions remove RULE         Remove a rule, given as one quoted
                                  'DECISION MATCH COMMAND'
  workflow list                   List workflow definitions, their sources
                                  and states
  workflow enable|disable NAME    Turn a project definition on or off
  workflow edit NAME              Edit a user definition in the editor
  workflow set NAME PATH          Write a user definition from PATH,
                                  or from stdin for -
  workflow add PATH               Create a definition from PATH,
                                  or from stdin for -
  workflow start NAME [PATH]      Start a definition with parameters from PATH
  workflow history NAME           List a definition's recent runs
  workflow control RUN_ID ACTION  Pause, resume or stop one run

  modality                        List every Modality category and
                                  operation with its availability, its
                                  reasons and its default and effective
                                  model; --json prints the snapshot
  modality set-default <category>[.<operation>] <provider>/<model>
                                  Set one operation's default model
  modality set-default <category>[.<operation>] --clear
                                  Clear it, restoring automatic resolution
  modality task list [--state S] [--category C] [--limit N] [--after ID]
                                  List Modality tasks, newest first
  modality task status ID         Print a task's state, progress and files
  modality task wait ID [--out DIR]
                                  Wait for a task; write its results with --out
  modality task cancel ID         Cancel a task
  image generate|edit PROMPT [FILE...] [--mask PATH]
  image enhance MODE [FILE...]    Submit an image task
  video generate|edit|enhance PROMPT [FILE...]
  speech synthesize TEXT
  speech transcribe FILE
  music|audio|motion generate PROMPT
  asset generate PROMPT [FILE...]
                                  Submit a task and write its results to
                                  --out (the current directory by default);
                                  --no-wait prints the task id only
  ocr FILE [--output-mode text|layout] [--out DIR]
                                  Recognize the text of an image or PDF;
                                  a short text prints inline and writes
                                  nothing, a longer one is written
                                  --param KEY=VALUE passes one adapter
                                  parameter: JSON when it parses as JSON,
                                  a string otherwise, so a string that
                                  would parse as JSON is written quoted
                                  (--param 'label="true"')
  recording [on|off]              Record model requests to the home's
                                  model-log/recordings.jsonl; prompts, code
                                  and tool output are written there
  realtime [--operation voice] [--model PROVIDER/MODEL]
                                  Open a realtime session; stdin lines are
                                  text frames and events print as JSON lines

  plugin list                     List plugins by name, the one in use
                                  and its status
  plugin slots [--json]           List replaceable built-in and default slots
  plugin init DIR [--template tool|slot|ui|pack] [--slot SLOT] [--force]
                                  Generate a zero-build TypeScript scaffold
  plugin check [DIR] [--json]     Validate a local plugin directory offline
  plugin install PATH|GIT_URL [--ref R] [--id ID] [--replace SLOT]
                 [--overwrite] [--no-enable]
                                  Install a plugin and turn it on
  plugin install --optional NAME [--id ID] [--overwrite] [--no-enable]
                                  Install an optional plugin the release ships
  plugin enable NAME [--use ID|builtin|default]
  plugin disable NAME
  plugin reload NAME              Reload a plugin after editing it
  plugin update ID                Load the latest commit of a Git plugin
  plugin remove ID
  runtime list                    List the plugin runtimes and their state
  runtime install node|python|uv  Acquire a plugin runtime and persist auto=on
  runtime enable NAME             Enable auto-start for a runtime (alias for
                                  runtime config NAME --auto on)
  runtime disable NAME            Disable auto-start for a runtime (alias for
                                  runtime config NAME --auto off)
  runtime config NAME             Set a runtime's --source or --auto
                                  and apply it

  daemon start                    Start the App Server if it is not running
  daemon stop                     Gracefully stop an existing daemon
  daemon vacuum [--database PATH] Remove content nothing references, then
                                  rewrite an offline database to reclaim
                                  space; --database defaults to the home's
                                  rust/dimcode.sqlite
  daemon migrate [--database PATH]
                                  Migrate an offline native database to the
                                  current storage format via a verified copy
                                  with backup; --database defaults to the
                                  home's rust/dimcode.sqlite
  import openwebui EXPORT WORKSPACE
                                  Stop the daemon first. Use an absolute
                                  path to an existing workspace directory.
                                  A parse error skips the entire export.
                                  Each chat commits separately, so a later
                                  write failure leaves earlier chats intact.
  migration [run|inspect] [--source OLD_HOME]
                                  Import or inspect Global and CN separately;
                                  Global stays in ~/.dim, CN in ~/.dimcode;
                                  confirm stopped clients or use
                                  --source-stopped
  migration list|show TASK|cancel TASK
                                  Read tasks or request cancellation
  migration retry TASK [--source OLD_HOME]
                                  Resume a task, reconciling imported objects
  share status|enable|disable|rename NAME|pair-code|reset|discover
  share peers [--json]            List computers paired via LAN or Tailscale
  share revoke ID [--json]        Revoke a single paired computer by ID
  share account claim              Claim a Dim account invitation
  share account computers          List computers authorized for this device
  share account connect SELECTOR   Connect to an authorized computer
  share tailscale allow NODE|tag:TAG
  share tailscale backend system|HOSTNAME
                                  Manage inbound sharing on this computer
  share forget TARGET             Forget a saved computer by address or name
  share connect ADDRESS [--pair] [--no-remember] [-- CLI_ARGS...]
                                  Open a native client on a shared computer
  web [--port N] [--no-open]      Hold the Web workspace until Ctrl+C
  web --off                       Turn off the daemon-owned Web switch
  web install                     Install this version's Web workspace

Options:
  -p, --prompt TEXT               The prompt: exec runs it and exits; tui
                                  sends it as the first message of an
                                  interactive session
  --image PATH                    Add a local image to exec, or to the tui
                                  first message (repeatable)
  --resume SESSION_ID             Attach and continue a persisted session
  --home PATH                     Product home (default: ~/.dimcode)
  --cwd PATH                      Workspace (default: current directory)
  --no-tui                        Line client instead of the terminal UI
  --fullscreen | --scrollback     Terminal UI mode; append 'default' to save it
  --target NAME                   Use a saved computer name or sharing address
  --server PATH                   Run a standalone dim-app-server binary;
                                  the default runs this executable's
                                  app-server subcommand
  --model-config PATH             Explicit API-key model configuration
  --model ID [--provider ID]      Temporary model selection (also on resume)
  --effort LEVEL                  Temporary reasoning effort (also on resume)
  --autocompact auto|TOKENS|N%    Temporary compaction window (k/m suffixes)
  --permission PRESET             read-only, workspace-write, auto-review,
                                  or full-access for a new session, or for
                                  the resumed main branch
  --worktree                      Start a new Session in a managed worktree
                                  of the workspace's repository, under the
                                  product home's worktrees directory
  --worktree-base REF             The commit that worktree starts from
                                  (default: HEAD)
  --worktree-branch NAME          The branch its creation makes (default:
                                  dim/TASK_ID); an existing branch is refused
  --env TARGET                    Allow execution environment TARGET in a new
                                  session (repeatable; use `e2b` for a new
                                  session-owned E2B sandbox)
  -h, --help                      Show this help without starting a daemon
  -V, --version                   Show version without starting a daemon

Model startup:
  --model ID overrides DIM_MODEL; --provider optionally names a configured
    Provider. A bare ID uses the effective Provider or an unambiguous match.
  --effort LEVEL overrides DIM_EFFORT_LEVEL, then the model's saved effort.
    LEVEL must be supported by the selected Provider model; service tier is
    preserved and the override is not saved as a model preference.
  DIM_BASE_URL + DIM_API_FORMAT select a Session-local direct connection.
    Both are required; they conflict with --provider and --model-config.
    A new Session also requires --model or DIM_MODEL; resume can retain its ID.
    DIM_API_FORMAT: anthropic, openai-chat, openai-responses, openai-compatible,
      gemini, xai or xai-responses. DIM_BASE_URL may include a gateway prefix.
  DIM_API_KEY uses x-api-key (anthropic), x-goog-api-key (gemini), or Bearer
    (other formats). DIM_AUTH_TOKEN uses Bearer for any format. Set at most one.
  DIM_CUSTOM_HEADERS is newline-separated Name: Value, split at the first colon.
    Names are case-insensitive; duplicates and generated auth conflicts fail.
    Credentials and headers require direct mode; anonymous gateways are allowed.
  DIM_USER_AGENT replaces the User-Agent on every chat model request. The App
    Server reads it once at startup, not this client; 1-512 printable ASCII,
    and it wins over the `provider` setting of the same thing.
  DIM_MAX_CONTEXT_TOKENS and DIM_MAX_OUTPUT_TOKENS declare positive capacities
    up to 9007199254740991; the request output allowance is derived from them.
    For openai-codex, a context window above the model's ceiling fails startup.
  --autocompact overrides DIM_AUTO_COMPACT_WINDOW: auto, a positive count
    optionally suffixed k/m (1000/1000000), or a percentage such as 40%.
    This window shapes compaction; it is not the model capacity.
  Effort, autocompact and capacity startup controls require the product Provider
    and cannot be used with --model-config; set API-key generation settings
    in that configuration file instead.
  Model overrides with --model-config require --provider, including on resume.
  Startup overrides apply before the first input, including on resume, without
    changing saved Providers, preferences, defaults or the daemon environment.
    Explicit overrides force complete configuration inheritance for new work.
    DIM_* startup inputs are ignored by help, version and management commands.

Examples (keep secrets in the environment, not command arguments):
  dimcode exec --model model-id --effort high --autocompact 128k -p 'Hello'
  DIM_BASE_URL=https://gateway.example/prefix DIM_API_FORMAT=openai-chat \
    DIM_MODEL=model-id dimcode exec -p 'Hello'
  dimcode exec resume SESSION_ID --effort low --autocompact auto -p 'Continue'

API-key configuration:
  To supply an API connection, use --model-config PATH with a JSON file:
    defaultModel: {providerId, modelId}; providers: [{id, kind, baseUrl,
      apiKeyEnv, headers, models: [{id, contextWindow, maxOutputTokens,
      config}]}].
  kind selects the API format, not the model name: anthropic, openai-responses,
    openai-chat, openai-compatible, gemini, xai or xai-responses.
  baseUrl is the API base URL; the selected format supplies the request path.
  apiKeyEnv names an environment variable, not the key itself. Keys use
    x-api-key for anthropic, x-goog-api-key for gemini, or Bearer otherwise.
  headers is a JSON object for additional request headers, including gateway
    authentication when needed. Keep credentials out of command arguments.
  Each model requires contextWindow, maxOutputTokens and config.maxTokens:
    the total context capacity, output capacity and request output budget.
  The daemon inherits its launch environment; a later client's environment
    does not update it. Use a separate --home for a different model config.
  Example: dimcode --home /path/to/isolated-home --model-config model.json

Interaction:
  Ctrl+C stops a running turn and waits for settlement;
    idle Ctrl+C or EOF exits.
  Without -p, exec reads redirected stdin through EOF, including with --image.
  Idle commands: /export <markdown|json> PATH, /rename TITLE|--clear, /exit.
  PATH is relative to the CLI current directory; ~ is literal.

  /permissions (aliases /approvals, /approval) selects a permission preset
    in the terminal UI (Read only, Workspace write, Auto review, Full access),
    with a Command rules row. The command sandbox is there too.
  The line prompt accepts PRESET, allow|deny exact|prefix COMMAND, or remove N.
  Approval accepts only y/yes; empty input denies. For a simple exec command,
    a/always also saves a command rule. Noninteractive approval exits 3.
  The terminal UI offers a newer version on its npm channel
    (alpha, beta or latest), installs it with the package manager it came from
    and restarts onto the session;
    DIMCODE_UPDATE_CHECK=0 skips that check.
  The terminal UI reports the run's state to the terminal (OSC 7501);
    DIM_TERMINAL_STATUS=off turns that off.
  A terminal that answers the startup probe's OSC 7501 query draws that record
    itself, so the window title stops turning there;
    DIM_TERMINAL_TITLE=always keeps its mark.
  It also draws a progress bar where the terminal is known to (OSC 9;4);
    DIM_TERMINAL_PROGRESS=off turns that off, =on draws it in any terminal.
  Questions take option numbers (comma separated for several) or 0 to type your
    own; empty input on the first question declines. Noninteractive questions
    exit 3.

  Account commands sign in to every Provider the daemon describes with a login
    method. A build without the Dim account provider says so and offers API-key
    Providers instead.

Exit codes:
  0 success, 1 configuration/transport error, a delete that removed nothing,
  a cleanup in which a delete failed or a result file that already exists,
  2 model/turn failure or a failed Modality task,
  3 interactive approval or answer required, 130 interrupted.
"#;

pub const ACP_HELP: &str = r#"Usage: dimcode [--home PATH] [--model-config PATH] acp [--agent ID] [--protocol v1|auto]

Run the Agent Client Protocol (ACP) stdio NDJSON gateway for editors and IDEs.

Protocol & framing:
  - Transport: newline-delimited JSON-RPC 2.0 on stdin/stdout (logs go to stderr only)
  - Negotiated version: ACP v1 by default. With auto, the client selects v1 or v2 (preview).
  - Max single frame size: 16 MiB (oversized lines return JSON-RPC -32600 frame_too_large)

Options:
  --agent ID             Default agent profile ID for new ACP sessions
  --protocol v1|auto     Use v1 (default) or negotiate during initialize
  --home PATH            Isolated Dim state directory (defaults to ~/.dimcode)
  --model-config PATH    Explicit model configuration JSON for this daemon profile
"#;

const USAGE_TASK: &str = "Use modality task list | status ID | wait ID [--out DIR] | cancel ID";

const USAGE_MODALITY: &str = "Use modality, modality set-default \
<category>[.<operation>] <provider>/<model> | --clear, or modality task";

const USAGE_SESSION: &str =
    "Use session export, session rename, session delete or session cleanup; see --help";

#[derive(Clone, Debug)]
pub struct McpImport {
    pub path: Option<String>,
    pub discover: bool,
    pub from: Option<String>,
    pub yes: bool,
    pub replace: Vec<String>,
    pub rename: Vec<(String, String)>,
    pub only: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum MigrationOperation {
    Inspect,
    Run,
    Retry(String),
    List,
    Show(String),
    Cancel(String),
}

#[derive(Clone, Debug)]
pub struct MigrationCommand {
    pub operation: MigrationOperation,
    pub source: Option<PathBuf>,
    pub source_stopped: bool,
}

#[derive(Clone, Debug)]
pub struct ImportCommand {
    pub export: PathBuf,
    pub cwd: PathBuf,
}

const MIGRATION_USAGE: &str = "Use migration [run|inspect] [--source OLD_HOME], migration retry TASK [--source OLD_HOME], or migration list|show TASK|cancel TASK; scripts must pass --source-stopped";
const IMPORT_USAGE: &str = "Use import openwebui EXPORT WORKSPACE";

fn parse_migration(args: &mut std::iter::Peekable<impl Iterator<Item = String>>) -> Result<Action> {
    let operation = match args.peek() {
        Some(value) if value.starts_with('-') => None,
        _ => args.next(),
    };
    let operation = match operation.as_deref() {
        None | Some("run") => MigrationOperation::Run,
        Some("inspect") => MigrationOperation::Inspect,
        Some("retry") => MigrationOperation::Retry(args.next().ok_or(MIGRATION_USAGE)?),
        Some("list") => MigrationOperation::List,
        Some("show") => MigrationOperation::Show(args.next().ok_or(MIGRATION_USAGE)?),
        Some("cancel") => MigrationOperation::Cancel(args.next().ok_or(MIGRATION_USAGE)?),
        _ => return Err(MIGRATION_USAGE.into()),
    };
    if matches!(&operation, MigrationOperation::Retry(id) | MigrationOperation::Show(id) | MigrationOperation::Cancel(id) if id == "--help" || id == "-h")
    {
        return Ok(Action::Help);
    }
    Ok(Action::Migration(MigrationCommand {
        operation,
        source: None,
        source_stopped: false,
    }))
}

fn parse_import(args: &mut impl Iterator<Item = String>) -> Result<Action> {
    match args.next().as_deref() {
        Some("--help" | "-h") => return Ok(Action::Help),
        Some("openwebui") => (),
        _ => return Err(IMPORT_USAGE.into()),
    }
    let export = args.next().ok_or(IMPORT_USAGE)?.into();
    let cwd = args.next().ok_or(IMPORT_USAGE)?.into();
    Ok(Action::Import(ImportCommand { export, cwd }))
}

#[derive(Clone, Debug)]
pub enum Action {
    Chat,
    Tui,
    Exec,
    Update {
        drain_timeout: Option<std::time::Duration>,
        no_wait: bool,
    },
    Share(Vec<String>),
    Migration(MigrationCommand),
    Import(ImportCommand),
    Acp {
        agent_id: Option<String>,
        protocols: Option<dim_acp::Protocols>,
        auth_setup: Option<String>,
    },
    Export {
        session_id: String,
        format: Format,
        output: Option<PathBuf>,
    },
    SessionRename {
        session_id: String,
        title: Option<String>,
        clear: bool,
    },
    SessionDelete {
        session_id: String,
    },
    SessionCleanup {
        older_than: Option<std::time::Duration>,
        keep: Option<usize>,
        yes: bool,
    },
    Worktree(crate::commands::worktree::Command),
    Timeline {
        session_id: String,
        output: Option<PathBuf>,
        database: Option<PathBuf>,
    },
    DaemonVacuum {
        database: Option<PathBuf>,
    },
    DaemonMigrate {
        database: Option<PathBuf>,
    },
    Login(Option<String>),
    Account(String),
    Logout(String),
    Models(String),
    McpList,
    McpLogin(String),
    McpLogout(String),
    McpEnable {
        id: String,
        enabled: bool,
    },
    McpDisconnect(String),
    McpImport(McpImport),
    Management(crate::model::session::ManagementRequest),
    Prompt(crate::commands::prompt::Command),
    Settings(crate::commands::settings::Command),
    Env(crate::commands::env::Command),
    ManagementEdit {
        area: crate::model::session::Area,
        id: Option<String>,
    },
    ManagementSet {
        area: crate::model::session::Area,
        id: Option<String>,
        path: std::path::PathBuf,
    },
    ManagementAdd {
        area: crate::model::session::Area,
        path: std::path::PathBuf,
    },
    ManagementStart {
        area: crate::model::session::Area,
        id: String,
        path: Option<std::path::PathBuf>,
    },
    WorkflowControl {
        run_id: String,
        action: String,
    },
    Recording {
        enabled: Option<bool>,
    },
    Plugin {
        method: String,
        params: serde_json::Value,
    },
    Modality(crate::commands::modality::Command),
    Realtime {
        operation: Option<String>,
    },
    RuntimeList,
    RuntimeInstall(String),
    RuntimeConfig {
        name: String,
        source: Option<String>,
        auto: Option<bool>,
    },
    DaemonStart,
    DaemonStop,
    Web {
        port: Option<u16>,
        open_browser: bool,
        off: bool,
    },
    WebInstall,
    DefaultTerminalMode {
        fullscreen: bool,
    },
    Help,
    AcpHelp,
    Version,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace(String);

impl Workspace {
    fn resolve(path: &Path) -> Result<Self> {
        match path.to_str() {
            Some(text) => Ok(Self(text.to_owned())),
            None => {
                Err(format!("The workspace path {} must be valid UTF-8", path.display()).into())
            }
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn path(&self) -> &Path {
        Path::new(&self.0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModalityFlags {
    pub out: Option<PathBuf>,
    pub no_wait: bool,
    pub state: Option<String>,
    pub category: Option<String>,
    pub limit: Option<u64>,
    pub after: Option<String>,
    pub output_mode: Option<String>,
}

#[derive(Clone)]
pub struct Options {
    pub action: Action,
    pub prompt: Option<String>,
    pub images: Vec<PathBuf>,
    pub json: bool,
    pub resume: Option<String>,
    pub home: PathBuf,
    pub home_explicit: bool,
    pub modality: ModalityFlags,
    cwd: PathBuf,
    remote_workspace: Option<String>,
    pub(crate) endpoint: Option<PathBuf>,
    pub(crate) named_target: Option<(String, usize)>,
    pub(crate) cwd_explicit: bool,
    workspace: Option<Workspace>,
    pub server: Option<PathBuf>,
    pub model_config: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub startup: Option<serde_json::Value>,
    pub permission: Option<PermissionPreset>,
    pub worktree: bool,
    pub worktree_base: Option<String>,
    pub worktree_branch: Option<String>,
    pub envs: Vec<String>,
    pub directory: Option<String>,
    pub device: bool,
    pub no_tui: bool,
    pub fullscreen: Option<bool>,
    pub refresh: bool,
    pub clear_preferences: Option<String>,
    pub set_limits: Option<String>,
    pub set_missing_limits: bool,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub redirect_uri: String,
    pub no_browser: bool,
    pub client_secret: bool,
    pub mcp_source: Option<String>,
}

impl Options {
    pub fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut options = Self {
            action: Action::Chat,
            prompt: None,
            images: Vec::new(),
            json: false,
            resume: None,
            home: default_home(),
            home_explicit: false,
            modality: ModalityFlags::default(),
            cwd: std::env::current_dir()?,
            remote_workspace: crate::commands::sharing::proxy()
                .and_then(|_| std::env::var("DIMCODE_TERMINAL_WORKSPACE").ok()),
            workspace: None,
            endpoint: crate::commands::sharing::proxy(),
            named_target: None,
            cwd_explicit: false,
            server: None,
            model_config: None,
            provider: None,
            model: None,
            effort: None,
            startup: None,
            permission: None,
            worktree: false,
            worktree_base: None,
            worktree_branch: None,
            envs: Vec::new(),
            directory: None,
            device: false,
            no_tui: false,
            fullscreen: None,
            refresh: false,
            clear_preferences: None,
            set_limits: None,
            set_missing_limits: false,
            context_window: None,
            max_output_tokens: None,
            redirect_uri: "http://localhost:54321/auth/callback".into(),
            no_browser: false,
            client_secret: false,
            mcp_source: None,
        };
        let mut args = args.collect::<Vec<_>>().into_iter().peekable();
        let total = args.len();
        let mut export_format = false;
        let mut autocompact = None;
        let mut source = None;
        while let Some(arg) = args.next() {
            let value = |args: &mut dyn Iterator<Item = String>| -> Result<String> {
                args.next()
                    .ok_or_else(|| format!("{arg} requires a value").into())
            };
            match arg.as_str() {
                "-h" | "--help" => {
                    options.action = if matches!(options.action, Action::Acp { .. }) {
                        Action::AcpHelp
                    } else {
                        Action::Help
                    };
                    return Ok(options);
                }
                "-V" | "--version" => {
                    options.action = Action::Version;
                    return Ok(options);
                }
                "-p" | "--prompt" => {
                    if options.prompt.replace(value(&mut args)?).is_some() {
                        return Err("Supply the prompt only once".into());
                    }
                }
                "--resume" => {
                    if options.resume.replace(value(&mut args)?).is_some() {
                        return Err("Supply the Session only once".into());
                    }
                }
                "--json" => options.json = true,
                "--source" => {
                    if source.replace(value(&mut args)?).is_some() {
                        return Err("Supply --source only once".into());
                    }
                }
                "--source-stopped" => {
                    let Action::Migration(command) = &mut options.action else {
                        return Err("--source-stopped requires migration".into());
                    };
                    command.source_stopped = true;
                }
                "--image" => options.images.push(PathBuf::from(value(&mut args)?)),
                "--format" => {
                    let Action::Export { format, .. } = &mut options.action else {
                        return Err("--format requires session export".into());
                    };
                    if export_format {
                        return Err("Supply the export format only once".into());
                    }
                    *format = value(&mut args)?.parse()?;
                    export_format = true;
                }
                "--output" => {
                    let (Action::Export { output, .. } | Action::Timeline { output, .. }) =
                        &mut options.action
                    else {
                        return Err("--output requires session export or export".into());
                    };
                    if output.replace(PathBuf::from(value(&mut args)?)).is_some() {
                        return Err("Supply the output path only once".into());
                    }
                }
                "--database" => {
                    let database = match &mut options.action {
                        Action::Timeline { database, .. } => database,
                        Action::DaemonVacuum { database } | Action::DaemonMigrate { database } => {
                            database
                        }
                        _ => {
                            return Err(
                                "--database requires export, daemon vacuum or daemon migrate"
                                    .into(),
                            );
                        }
                    };
                    if database.replace(PathBuf::from(value(&mut args)?)).is_some() {
                        return Err("Supply the database path only once".into());
                    }
                }
                "--clear" => match &mut options.action {
                    Action::SessionRename { clear, .. } => *clear = true,
                    Action::Modality(crate::commands::modality::Command::SetDefault {
                        clear,
                        ..
                    }) => {
                        *clear = true;
                    }
                    _ => {
                        return Err(
                            "--clear requires session rename or modality set-default".into()
                        );
                    }
                },
                "--out" => {
                    let Action::Modality(command) = &options.action else {
                        return Err("--out requires a submission, modality task wait or ocr".into());
                    };
                    if !matches!(
                        command,
                        crate::commands::modality::Command::TaskWait { .. }
                            | crate::commands::modality::Command::Ocr { .. }
                    ) {
                        return Err("--out requires a submission, modality task wait or ocr".into());
                    }
                    options.modality.out = Some(PathBuf::from(value(&mut args)?));
                }
                "--no-wait" => match &mut options.action {
                    Action::Modality(crate::commands::modality::Command::Ocr { .. }) => {
                        options.modality.no_wait = true;
                    }
                    Action::Update {
                        drain_timeout,
                        no_wait,
                    } => {
                        if drain_timeout.is_some() {
                            return Err("Cannot combine --no-wait and --drain-timeout".into());
                        }
                        *no_wait = true;
                    }
                    _ => return Err("--no-wait requires a submission, ocr or update".into()),
                },
                "--drain-timeout" => {
                    let Action::Update {
                        drain_timeout,
                        no_wait,
                    } = &mut options.action
                    else {
                        return Err("--drain-timeout requires update".into());
                    };
                    if *no_wait {
                        return Err("Cannot combine --no-wait and --drain-timeout".into());
                    }
                    let raw = value(&mut args)?;
                    let seconds: u64 = raw.parse().map_err(|_| {
                        format!("--drain-timeout expects a non-negative integer number of seconds, not {raw}")
                    })?;
                    if drain_timeout
                        .replace(std::time::Duration::from_secs(seconds))
                        .is_some()
                    {
                        return Err("Supply --drain-timeout only once".into());
                    }
                }
                "--output-mode" => {
                    let Action::Modality(crate::commands::modality::Command::Ocr { .. }) =
                        &options.action
                    else {
                        return Err("--output-mode requires ocr".into());
                    };
                    let mode = value(&mut args)?;
                    if mode != "text" && mode != "layout" {
                        return Err(format!("--output-mode is text or layout, not {mode}").into());
                    }
                    options.modality.output_mode = Some(mode);
                }
                "--state" => {
                    let Action::Modality(crate::commands::modality::Command::TaskList) =
                        &options.action
                    else {
                        return Err("--state requires modality task list".into());
                    };
                    options.modality.state = Some(value(&mut args)?);
                }
                "--category" => {
                    let Action::Modality(crate::commands::modality::Command::TaskList) =
                        &options.action
                    else {
                        return Err("--category requires modality task list".into());
                    };
                    options.modality.category = Some(value(&mut args)?);
                }
                "--limit" => {
                    let Action::Modality(crate::commands::modality::Command::TaskList) =
                        &options.action
                    else {
                        return Err("--limit requires modality task list".into());
                    };
                    let limit = value(&mut args)?;
                    options.modality.limit =
                        Some(limit.parse().map_err(|_| {
                            format!("--limit takes a number of tasks, not {limit}")
                        })?);
                }
                "--after" => {
                    let Action::Modality(crate::commands::modality::Command::TaskList) =
                        &options.action
                    else {
                        return Err("--after requires modality task list".into());
                    };
                    options.modality.after = Some(value(&mut args)?);
                }
                "--older-than" => {
                    let age = value(&mut args)?;
                    match &mut options.action {
                        Action::SessionCleanup { older_than, .. } => {
                            if older_than.replace(parse_age(&age)?).is_some() {
                                return Err("Supply --older-than only once".into());
                            }
                        }
                        Action::Worktree(crate::commands::worktree::Command::Prune {
                            older_than,
                            ..
                        }) => {
                            parse_age(&age)?;
                            if older_than.replace(age).is_some() {
                                return Err("Supply --older-than only once".into());
                            }
                        }
                        _ => {
                            return Err(
                                "--older-than requires session cleanup or worktree prune".into()
                            );
                        }
                    }
                }
                "--keep" => {
                    let count = parse_count("--keep", &value(&mut args)?)?;
                    match &mut options.action {
                        Action::SessionCleanup { keep, .. } => {
                            if keep.replace(count).is_some() {
                                return Err("Supply --keep only once".into());
                            }
                        }
                        Action::Worktree(crate::commands::worktree::Command::Prune {
                            keep,
                            ..
                        }) => {
                            if keep.replace(count).is_some() {
                                return Err("Supply --keep only once".into());
                            }
                        }
                        _ => return Err("--keep requires session cleanup or worktree prune".into()),
                    }
                }
                "--yes" => match &mut options.action {
                    Action::SessionCleanup { yes, .. } => *yes = true,
                    Action::Worktree(crate::commands::worktree::Command::Prune { yes, .. }) => {
                        *yes = true;
                    }
                    Action::McpImport(import) => import.yes = true,
                    _ => {
                        return Err(
                            "--yes requires session cleanup, worktree prune or mcp import".into(),
                        );
                    }
                },
                "--force" => match &mut options.action {
                    Action::Worktree(
                        crate::commands::worktree::Command::Remove { force, .. }
                        | crate::commands::worktree::Command::Prune { force, .. },
                    ) => *force = true,
                    _ => return Err("--force requires worktree remove or worktree prune".into()),
                },
                "--discover" => {
                    let Action::McpImport(import) = &mut options.action else {
                        return Err("--discover requires mcp import".into());
                    };
                    import.discover = true;
                }
                "--from" => {
                    let Action::McpImport(import) = &mut options.action else {
                        return Err("--from requires mcp import".into());
                    };
                    if import.from.replace(value(&mut args)?).is_some() {
                        return Err("Supply --from only once".into());
                    }
                }
                "--replace" => {
                    let Action::McpImport(import) = &mut options.action else {
                        return Err("--replace requires mcp import".into());
                    };
                    import.replace.push(value(&mut args)?);
                }
                "--rename" => {
                    let given = value(&mut args)?;
                    let Action::McpImport(import) = &mut options.action else {
                        return Err("--rename requires mcp import".into());
                    };
                    let Some((old, new)) = given.split_once('=') else {
                        return Err("--rename takes OLD=NEW".into());
                    };
                    if old.trim().is_empty() || new.trim().is_empty() {
                        return Err("--rename takes OLD=NEW with both ids nonempty".into());
                    }
                    import.rename.push((old.to_owned(), new.to_owned()));
                }
                "--only" => {
                    let Action::McpImport(import) = &mut options.action else {
                        return Err("--only requires mcp import".into());
                    };
                    import.only.push(value(&mut args)?);
                }
                "--home" => {
                    options.home = PathBuf::from(value(&mut args)?);
                    options.home_explicit = true;
                }
                "--target" => {
                    let index = total - args.len() - 1;
                    if options
                        .named_target
                        .replace((value(&mut args)?, index))
                        .is_some()
                    {
                        return Err("Supply --target only once".into());
                    }
                }
                "--cwd" => {
                    options.cwd_explicit = true;
                    let path = value(&mut args)?;
                    if options.endpoint.is_some() {
                        options.remote_workspace = Some(path);
                    } else {
                        options.cwd = path.into();
                    }
                }
                "--server" => options.server = Some(PathBuf::from(value(&mut args)?)),
                "--model-config" => options.model_config = Some(PathBuf::from(value(&mut args)?)),
                "--provider" => options.provider = Some(value(&mut args)?),
                "--model" => options.model = Some(value(&mut args)?),
                "--effort" => {
                    if options.effort.replace(value(&mut args)?).is_some() {
                        return Err("Supply --effort only once".into());
                    }
                }
                "--autocompact" => {
                    if autocompact.replace(value(&mut args)?).is_some() {
                        return Err("Supply --autocompact only once".into());
                    }
                }
                "--permission" => {
                    let preset = permission::parse_preset(&value(&mut args)?)?;
                    if options.permission.replace(preset).is_some() {
                        return Err("Supply --permission only once".into());
                    }
                }
                "--worktree" => options.worktree = true,
                "--worktree-base" => {
                    if options.worktree_base.replace(value(&mut args)?).is_some() {
                        return Err("Supply --worktree-base only once".into());
                    }
                }
                "--worktree-branch" => {
                    if options.worktree_branch.replace(value(&mut args)?).is_some() {
                        return Err("Supply --worktree-branch only once".into());
                    }
                }
                "--env" => {
                    let target = value(&mut args)?;
                    if target.trim().is_empty() {
                        return Err("--env requires a non-empty environment name".into());
                    }
                    options.envs.push(target);
                }
                "--directory" => options.directory = Some(value(&mut args)?),
                "--redirect-uri" => options.redirect_uri = value(&mut args)?,
                "--device" => options.device = true,
                "--no-tui" => options.no_tui = true,
                "--fullscreen" | "--scrollback" => {
                    let fullscreen = arg == "--fullscreen";
                    if args.peek().is_some_and(|next| next == "default") {
                        args.next();
                        options.action = Action::DefaultTerminalMode { fullscreen };
                    } else {
                        options.fullscreen = Some(fullscreen);
                    }
                }
                "--refresh" => options.refresh = true,
                "--set-limits" => {
                    if options.set_limits.replace(value(&mut args)?).is_some() {
                        return Err("Supply the model to set limits for only once".into());
                    }
                }
                "--set-missing-limits" => options.set_missing_limits = true,
                "--context-window" => {
                    let limit = parse_limit("--context-window", &value(&mut args)?)?;
                    if options.context_window.replace(limit).is_some() {
                        return Err("Supply --context-window only once".into());
                    }
                }
                "--max-output-tokens" => {
                    let limit = parse_limit("--max-output-tokens", &value(&mut args)?)?;
                    if options.max_output_tokens.replace(limit).is_some() {
                        return Err("Supply --max-output-tokens only once".into());
                    }
                }
                "--clear-preferences" => {
                    if options
                        .clear_preferences
                        .replace(value(&mut args)?)
                        .is_some()
                    {
                        return Err("Supply the model to clear only once".into());
                    }
                }
                "--no-browser" => options.no_browser = true,
                "--client-secret" => options.client_secret = true,
                value if value.starts_with("--client-secret=") => {
                    return Err(
                        "Use --client-secret without a value; enter the secret at the hidden prompt"
                            .into(),
                    );
                }
                "acp" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Acp {
                        agent_id: None,
                        protocols: None,
                        auth_setup: None,
                    };
                }
                "--agent" => {
                    let Action::Acp { agent_id, .. } = &mut options.action else {
                        return Err("--agent requires acp".into());
                    };
                    if agent_id.replace(value(&mut args)?).is_some() {
                        return Err("Supply --agent only once".into());
                    }
                }
                "--protocol" => {
                    let Action::Acp { protocols, .. } = &mut options.action else {
                        return Err("--protocol requires acp".into());
                    };
                    if protocols.is_some() {
                        return Err("Supply --protocol only once".into());
                    }
                    *protocols = Some(match value(&mut args)?.as_str() {
                        "v1" => dim_acp::Protocols::V1,
                        "auto" => dim_acp::Protocols::Auto,
                        raw => return Err(format!("--protocol is v1 or auto, not {raw}").into()),
                    });
                }
                "--auth-setup" => {
                    let Action::Acp { auth_setup, .. } = &mut options.action else {
                        return Err("--auth-setup requires acp".into());
                    };
                    if auth_setup.replace(value(&mut args)?).is_some() {
                        return Err("Supply --auth-setup only once".into());
                    }
                }
                "tui" if matches!(options.action, Action::Chat) => options.action = Action::Tui,
                "exec" if matches!(options.action, Action::Chat) => options.action = Action::Exec,
                "update" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Update {
                        drain_timeout: None,
                        no_wait: false,
                    }
                }
                "resume" if matches!(options.action, Action::Exec) => {
                    if options.resume.replace(value(&mut args)?).is_some() {
                        return Err("Supply the Session only once".into());
                    }
                }
                "session" if matches!(options.action, Action::Chat) => {
                    match value(&mut args)?.as_str() {
                        "-h" | "--help" => {
                            options.action = Action::Help;
                            return Ok(options);
                        }
                        "export" => {
                            options.action = Action::Export {
                                session_id: value(&mut args)?,
                                format: Format::Markdown,
                                output: None,
                            };
                        }
                        "rename" => {
                            let session_id = value(&mut args)?;
                            let title = match args.peek().map(String::as_str) {
                                Some(next) if !next.starts_with("--") => Some(value(&mut args)?),
                                _ => None,
                            };
                            options.action = Action::SessionRename {
                                session_id,
                                title,
                                clear: false,
                            };
                        }
                        "delete" => {
                            options.action = Action::SessionDelete {
                                session_id: value(&mut args)?,
                            };
                        }
                        "cleanup" => {
                            options.action = Action::SessionCleanup {
                                older_than: None,
                                keep: None,
                                yes: false,
                            };
                        }
                        _ => return Err(USAGE_SESSION.into()),
                    }
                }
                "worktree" if matches!(options.action, Action::Chat) => {
                    use crate::commands::worktree::Command;
                    options.action = match args.next().as_deref() {
                        Some("list") => Action::Worktree(Command::List),
                        Some("remove") => Action::Worktree(Command::Remove {
                            task_id: value(&mut args)?,
                            force: false,
                        }),
                        Some("prune") => Action::Worktree(Command::Prune {
                            older_than: None,
                            keep: None,
                            yes: false,
                            force: false,
                        }),
                        _ => return Err(crate::commands::worktree::USAGE.into()),
                    };
                }
                "export" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Timeline {
                        session_id: value(&mut args)?,
                        output: None,
                        database: None,
                    };
                }
                "plugin" if matches!(options.action, Action::Chat) => {
                    let (method, params) = crate::commands::plugin::parse(&mut args)?;
                    options.action = Action::Plugin { method, params };
                }
                "modality" if matches!(options.action, Action::Chat) => {
                    use crate::commands::modality::Command;
                    let verb = match args.peek().map(String::as_str) {
                        Some(next) if !next.starts_with("--") => Some(value(&mut args)?),
                        _ => None,
                    };
                    options.action = Action::Modality(match verb.as_deref() {
                        None => Command::List,
                        Some("set-default") => {
                            let operation = value(&mut args)?;
                            let model = match args.peek().map(String::as_str) {
                                Some(next) if !next.starts_with("--") => Some(value(&mut args)?),
                                _ => None,
                            };
                            Command::SetDefault {
                                operation,
                                model,
                                clear: false,
                            }
                        }
                        Some("task") => match value(&mut args)?.as_str() {
                            "list" => Command::TaskList,
                            "status" => Command::TaskStatus {
                                task_id: value(&mut args)?,
                            },
                            "wait" => Command::TaskWait {
                                task_id: value(&mut args)?,
                            },
                            "cancel" => Command::TaskCancel {
                                task_id: value(&mut args)?,
                            },
                            _ => return Err(USAGE_TASK.into()),
                        },
                        Some(_) => return Err(USAGE_MODALITY.into()),
                    });
                }
                "image" | "video" | "speech" | "music" | "audio" | "asset" | "motion"
                    if matches!(options.action, Action::Chat) =>
                {
                    let category = arg.clone();
                    let submit = crate::commands::modality::media::parse(
                        &category,
                        &mut args,
                        &mut options.json,
                        &mut options.modality,
                    )?;
                    options.action =
                        Action::Modality(crate::commands::modality::Command::Submit(submit));
                }
                "ocr" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Modality(crate::commands::modality::Command::Ocr {
                        file: PathBuf::from(value(&mut args)?),
                    });
                }
                "realtime" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Realtime { operation: None };
                }
                "--operation" => {
                    let Action::Realtime { operation } = &mut options.action else {
                        return Err("--operation requires realtime".into());
                    };
                    if operation.replace(value(&mut args)?).is_some() {
                        return Err("Supply --operation only once".into());
                    }
                }
                "migration" if matches!(options.action, Action::Chat) => {
                    options.action = parse_migration(&mut args)?;
                    if matches!(options.action, Action::Help) {
                        return Ok(options);
                    }
                }
                "import" if matches!(options.action, Action::Chat) => {
                    options.action = parse_import(&mut args)?;
                    if matches!(options.action, Action::Help) {
                        return Ok(options);
                    }
                }
                "runtime" if matches!(options.action, Action::Chat) => {
                    options.action = match value(&mut args)?.as_str() {
                        "list" => Action::RuntimeList,
                        "install" => Action::RuntimeInstall(value(&mut args)?),
                        "enable" => Action::RuntimeConfig {
                            name: value(&mut args)?,
                            source: None,
                            auto: Some(true),
                        },
                        "disable" => Action::RuntimeConfig {
                            name: value(&mut args)?,
                            source: None,
                            auto: Some(false),
                        },
                        "config" => {
                            let name = value(&mut args)?;
                            let (mut source, mut auto) = (None, None);
                            while let Some(flag) = args.next() {
                                let given = args
                                    .next()
                                    .ok_or_else(|| format!("{flag} requires a value"))?;
                                match flag.as_str() {
                                    "--source" => match given.as_str() {
                                        "download" | "system" => source = Some(given),
                                        other => {
                                            return Err(format!(
                                                "--source is download or system, not {other}"
                                            )
                                            .into());
                                        }
                                    },
                                    "--auto" => match given.as_str() {
                                        "on" => auto = Some(true),
                                        "off" => auto = Some(false),
                                        other => {
                                            return Err(format!(
                                                "--auto is on or off, not {other}"
                                            )
                                            .into());
                                        }
                                    },
                                    other => {
                                        return Err(format!(
                                            "Use runtime config NAME [--source download|system] \
                                             [--auto on|off], not {other}"
                                        )
                                        .into());
                                    }
                                }
                            }
                            Action::RuntimeConfig { name, source, auto }
                        }
                        _ => {
                            return Err(
                                "Use runtime list, runtime install, runtime enable, runtime disable or runtime config".into(),
                            );
                        }
                    };
                }
                "mcp" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    options.action = match value(&mut args)?.as_str() {
                        "list" => Action::McpList,
                        "login" => {
                            let id = loop {
                                match value(&mut args)?.as_str() {
                                    "--no-browser" => options.no_browser = true,
                                    "--client-secret" => options.client_secret = true,
                                    value if value.starts_with("--") => {
                                        return Err(
                                            "Use mcp login ID [--no-browser] [--client-secret]"
                                                .into(),
                                        );
                                    }
                                    value => break value.to_owned(),
                                }
                            };
                            Action::McpLogin(id)
                        }
                        "logout" => Action::McpLogout(value(&mut args)?),
                        "disconnect" => Action::McpDisconnect(value(&mut args)?),
                        command @ ("enable" | "disable") => Action::McpEnable {
                            id: value(&mut args)?,
                            enabled: command == "enable",
                        },
                        "add" => Action::ManagementAdd {
                            area: Area::Mcp,
                            path: value(&mut args)?.into(),
                        },
                        "import" => {
                            let path = match args.peek().map(|next| next.starts_with("--")) {
                                Some(false) => Some(value(&mut args)?),
                                _ => None,
                            };
                            Action::McpImport(McpImport {
                                path,
                                discover: false,
                                from: None,
                                yes: false,
                                replace: Vec::new(),
                                rename: Vec::new(),
                                only: Vec::new(),
                            })
                        }
                        "edit" => Action::ManagementEdit {
                            area: Area::Mcp,
                            id: Some(value(&mut args)?),
                        },
                        "set" => Action::ManagementSet {
                            area: Area::Mcp,
                            id: Some(value(&mut args)?),
                            path: value(&mut args)?.into(),
                        },
                        "remove" => Action::Management(ManagementRequest {
                            area: Area::Mcp,
                            action: ManagementAction::Remove {
                                id: value(&mut args)?,
                                source: None,
                            },
                        }),
                        "test" => Action::Management(ManagementRequest {
                            area: Area::Mcp,
                            action: ManagementAction::Run {
                                id: value(&mut args)?,
                                source: None,
                                document: None,
                                seed: None,
                            },
                        }),
                        "inspect" => Action::Management(ManagementRequest {
                            area: Area::Mcp,
                            action: ManagementAction::Inspect {
                                id: value(&mut args)?,
                                source: None,
                            },
                        }),
                        _ => {
                            return Err("Use mcp list, mcp add PATH, mcp import PATH [--yes] | --from ID [--yes] | --discover, mcp edit ID, mcp set ID PATH, mcp remove ID, mcp test ID, mcp inspect ID, mcp disconnect ID, mcp login ID, mcp logout ID, mcp enable ID or mcp disable ID".into());
                        }
                    };
                }
                "skills" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    let verb = value(&mut args)?;
                    let action = match verb.as_str() {
                        "list" => ManagementAction::List,
                        "reload" => ManagementAction::Reload,
                        command @ ("enable" | "disable") => ManagementAction::Toggle {
                            id: value(&mut args)?,
                            source: None,
                            enabled: command == "enable",
                        },
                        _ => {
                            return Err(
                                "Use skills list, skills enable ID, skills disable ID or skills reload"
                                    .into(),
                            );
                        }
                    };
                    options.action = Action::Management(ManagementRequest {
                        area: Area::Skills,
                        action,
                    });
                }
                "prompt" if matches!(options.action, Action::Chat) => {
                    use crate::commands::prompt::{Command, field};
                    options.action = match args.next().as_deref() {
                        None => Action::Prompt(Command::List),
                        Some("show") => Action::Prompt(Command::Show {
                            field: field(&value(&mut args)?)?,
                        }),
                        Some("edit") => Action::Prompt(Command::Edit {
                            field: field(&value(&mut args)?)?,
                        }),
                        Some("set") => Action::Prompt(Command::Set {
                            field: field(&value(&mut args)?)?,
                            path: value(&mut args)?,
                        }),
                        Some("reset") => Action::Prompt(Command::Reset {
                            field: field(&value(&mut args)?)?,
                        }),
                        Some(other) => {
                            return Err(format!(
                                "Use prompt [show|edit|set|reset] NAME, or prompt alone to list; {other} is not a prompt command"
                            )
                            .into());
                        }
                    };
                }
                "settings" if matches!(options.action, Action::Chat) => {
                    use crate::commands::settings::Command;
                    options.action = match args.next().as_deref() {
                        None | Some("list") => Action::Settings(Command::List),
                        Some("get") => Action::Settings(Command::Get {
                            source: value(&mut args)?,
                        }),
                        Some("edit") => Action::Settings(Command::Edit {
                            source: value(&mut args)?,
                        }),
                        Some("set") => Action::Settings(Command::Set {
                            source: value(&mut args)?,
                            path: value(&mut args)?,
                        }),
                        Some("reset") => Action::Settings(Command::Reset {
                            source: value(&mut args)?,
                        }),
                        Some(other) => {
                            return Err(format!(
                                "Use settings list, settings get|edit|reset SOURCE or settings set SOURCE PATH; {other} is not a settings command"
                            )
                            .into());
                        }
                    };
                }
                "env" if matches!(options.action, Action::Chat) => {
                    use crate::commands::env::Command;
                    options.action = match args.next().as_deref() {
                        None | Some("list") => Action::Env(Command::List),
                        Some("connect") => {
                            let name = value(&mut args)?;
                            let mut template = None;
                            let mut timeout_seconds = None;
                            let mut remote_root = None;
                            let mut endpoint_binary = None;
                            let mut remote_binary_path = None;
                            let mut ready_timeout_seconds = None;
                            while let Some(flag) = args.next() {
                                match flag.as_str() {
                                    "--template" => template = Some(value(&mut args)?),
                                    "--timeout" => {
                                        timeout_seconds =
                                            Some(value(&mut args)?.parse::<u64>().map_err(
                                                |_| "--timeout must be a positive integer",
                                            )?);
                                    }
                                    "--remote-root" => remote_root = Some(value(&mut args)?),
                                    "--endpoint-binary" => {
                                        endpoint_binary = Some(value(&mut args)?)
                                    }
                                    "--remote-binary-path" => {
                                        remote_binary_path = Some(value(&mut args)?)
                                    }
                                    "--ready-timeout" => {
                                        ready_timeout_seconds =
                                            Some(value(&mut args)?.parse::<u64>().map_err(
                                                |_| "--ready-timeout must be a positive integer",
                                            )?);
                                    }
                                    "--json" => options.json = true,
                                    "--home" => {
                                        options.home = PathBuf::from(value(&mut args)?);
                                        options.home_explicit = true;
                                    }
                                    "--target" => {
                                        let target = value(&mut args)?;
                                        options.named_target = Some((target, 0));
                                    }
                                    "--server" => {
                                        options.server = Some(PathBuf::from(value(&mut args)?));
                                    }
                                    other => {
                                        return Err(
                                            format!("Unknown env connect option: {other}").into()
                                        );
                                    }
                                }
                            }
                            Action::Env(Command::Connect {
                                name,
                                template,
                                timeout_seconds,
                                remote_root,
                                endpoint_binary,
                                remote_binary_path,
                                ready_timeout_seconds,
                            })
                        }
                        Some("disconnect") => Action::Env(Command::Disconnect {
                            name: value(&mut args)?,
                        }),
                        Some("link") => {
                            use crate::commands::env::LinkCommand;
                            match args.next().as_deref() {
                                None | Some("list") => {
                                    Action::Env(Command::Link(LinkCommand::List))
                                }
                                Some("install") => {
                                    let plugin = value(&mut args)?;
                                    let mut release_url = None;
                                    let mut force = false;
                                    while let Some(flag) = args.next() {
                                        match flag.as_str() {
                                            "--force" => force = true,
                                            "--release-url" => {
                                                release_url = Some(value(&mut args)?)
                                            }
                                            "--json" => options.json = true,
                                            "--home" => {
                                                options.home = PathBuf::from(value(&mut args)?);
                                                options.home_explicit = true;
                                            }
                                            "--target" => {
                                                let target = value(&mut args)?;
                                                options.named_target = Some((target, 0));
                                            }
                                            "--server" => {
                                                options.server =
                                                    Some(PathBuf::from(value(&mut args)?));
                                            }
                                            other => {
                                                return Err(format!(
                                                    "Unknown env link install option: {other}"
                                                )
                                                .into());
                                            }
                                        }
                                    }
                                    Action::Env(Command::Link(LinkCommand::Install {
                                        plugin,
                                        release_url,
                                        force,
                                    }))
                                }
                                Some("add") | Some("set") => {
                                    let id = value(&mut args)?;
                                    let plugin = value(&mut args)?;
                                    let mut config = None;
                                    let mut config_file = None;
                                    let mut address = None;
                                    let mut token_file = None;
                                    let mut ca = None;
                                    let mut cert = None;
                                    let mut key = None;
                                    let mut enabled = true;
                                    let mut auto_install = true;
                                    let mut release_url = None;
                                    while let Some(flag) = args.next() {
                                        match flag.as_str() {
                                            "--config" => config = Some(value(&mut args)?),
                                            "--config-file" => {
                                                config_file = Some(PathBuf::from(value(&mut args)?))
                                            }
                                            "--address" => address = Some(value(&mut args)?),
                                            "--token-file" => token_file = Some(value(&mut args)?),
                                            "--ca" => ca = Some(value(&mut args)?),
                                            "--cert" => cert = Some(value(&mut args)?),
                                            "--key" => key = Some(value(&mut args)?),
                                            "--disabled" => enabled = false,
                                            "--no-install" => auto_install = false,
                                            "--release-url" => {
                                                release_url = Some(value(&mut args)?)
                                            }
                                            "--json" => options.json = true,
                                            "--home" => {
                                                options.home = PathBuf::from(value(&mut args)?);
                                                options.home_explicit = true;
                                            }
                                            "--target" => {
                                                let target = value(&mut args)?;
                                                options.named_target = Some((target, 0));
                                            }
                                            "--server" => {
                                                options.server =
                                                    Some(PathBuf::from(value(&mut args)?));
                                            }
                                            other => {
                                                return Err(format!(
                                                    "Unknown env link add option: {other}"
                                                )
                                                .into());
                                            }
                                        }
                                    }
                                    Action::Env(Command::Link(LinkCommand::Add {
                                        id,
                                        plugin,
                                        config,
                                        config_file,
                                        address,
                                        token_file,
                                        ca,
                                        cert,
                                        key,
                                        enabled,
                                        auto_install,
                                        release_url,
                                    }))
                                }
                                Some("remove") | Some("rm") => {
                                    Action::Env(Command::Link(LinkCommand::Remove {
                                        id: value(&mut args)?,
                                    }))
                                }
                                Some(other) => {
                                    return Err(format!(
                                        "Use env link list, env link install PLUGIN, env link add ID PLUGIN [...] or env link remove ID; {other} is not an env link command"
                                    )
                                    .into());
                                }
                            }
                        }
                        Some("expose") => {
                            use crate::commands::env::ExposeCommand;
                            match args.next().as_deref() {
                                None | Some("status") => {
                                    Action::Env(Command::Expose(ExposeCommand::Status))
                                }
                                Some("on") | Some("enable") => {
                                    let mut target = None;
                                    while let Some(flag) = args.next() {
                                        match flag.as_str() {
                                            "--name" | "--target" => {
                                                target = Some(value(&mut args)?)
                                            }
                                            "--json" => options.json = true,
                                            "--home" => {
                                                options.home = PathBuf::from(value(&mut args)?);
                                                options.home_explicit = true;
                                            }
                                            "--server" => {
                                                options.server =
                                                    Some(PathBuf::from(value(&mut args)?));
                                            }
                                            other
                                                if !other.starts_with('-') && target.is_none() =>
                                            {
                                                target = Some(other.to_owned());
                                            }
                                            other => {
                                                return Err(format!(
                                                    "Unknown env expose on option: {other}"
                                                )
                                                .into());
                                            }
                                        }
                                    }
                                    Action::Env(Command::Expose(ExposeCommand::Set {
                                        enabled: true,
                                        target,
                                    }))
                                }
                                Some("off") | Some("disable") => {
                                    Action::Env(Command::Expose(ExposeCommand::Set {
                                        enabled: false,
                                        target: None,
                                    }))
                                }
                                Some(other) => {
                                    return Err(format!(
                                        "Use env expose status, env expose on [NAME] or env expose off; {other} is not an env expose command"
                                    )
                                    .into());
                                }
                            }
                        }
                        Some("share") | Some("shared") => {
                            use crate::commands::env::ShareCommand;
                            match args.next().as_deref() {
                                None | Some("list") | Some("peers") => {
                                    Action::Env(Command::Share(ShareCommand::List))
                                }
                                Some("connect") => {
                                    let address = value(&mut args)?;
                                    let mut target = None;
                                    let mut identity = None;
                                    while let Some(flag) = args.next() {
                                        match flag.as_str() {
                                            "--name" => target = Some(value(&mut args)?),
                                            "--identity" => identity = Some(value(&mut args)?),
                                            "--json" => options.json = true,
                                            "--home" => {
                                                options.home = PathBuf::from(value(&mut args)?);
                                                options.home_explicit = true;
                                            }
                                            "--target" => {
                                                let named = value(&mut args)?;
                                                options.named_target = Some((named, 0));
                                            }
                                            "--server" => {
                                                options.server =
                                                    Some(PathBuf::from(value(&mut args)?));
                                            }
                                            other => {
                                                return Err(format!(
                                                    "Unknown env share connect option: {other}"
                                                )
                                                .into());
                                            }
                                        }
                                    }
                                    Action::Env(Command::Share(ShareCommand::Connect {
                                        address,
                                        target,
                                        identity,
                                    }))
                                }
                                Some("disconnect") | Some("rm") => {
                                    Action::Env(Command::Share(ShareCommand::Disconnect {
                                        target: value(&mut args)?,
                                    }))
                                }
                                Some(other) => {
                                    return Err(format!(
                                        "Use env share list, env share connect ADDRESS [--name TARGET] or env share disconnect TARGET; {other} is not an env share command"
                                    )
                                    .into());
                                }
                            }
                        }
                        Some(other) => {
                            return Err(format!(
                                "Use env list, env connect NAME [...], env disconnect NAME, env expose ..., env share ... or env link ...; {other} is not an env command"
                            )
                            .into());
                        }
                    };
                }
                "hooks" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    let verb = value(&mut args)?;
                    options.action = match verb.as_str() {
                        "list" => Action::Management(ManagementRequest {
                            area: Area::Hooks,
                            action: ManagementAction::List,
                        }),
                        command @ ("enable" | "disable") => Action::Management(ManagementRequest {
                            area: Area::Hooks,
                            action: ManagementAction::Toggle {
                                id: crate::commands::management::hooks::PROJECT.to_owned(),
                                source: None,
                                enabled: command == "enable",
                            },
                        }),
                        "edit" => Action::ManagementEdit {
                            area: Area::Hooks,
                            id: None,
                        },
                        "set" => Action::ManagementSet {
                            area: Area::Hooks,
                            id: None,
                            path: value(&mut args)?.into(),
                        },
                        _ => {
                            return Err(
                                "Use hooks list, hooks enable, hooks disable, hooks edit or hooks set PATH"
                                    .into(),
                            );
                        }
                    };
                }
                "scheduled" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    let verb = value(&mut args)?;
                    options.action = match verb.as_str() {
                        "list" => Action::Management(ManagementRequest {
                            area: Area::Scheduled,
                            action: ManagementAction::List,
                        }),
                        command @ ("enable" | "disable") => Action::Management(ManagementRequest {
                            area: Area::Scheduled,
                            action: ManagementAction::Toggle {
                                id: value(&mut args)?,
                                source: None,
                                enabled: command == "enable",
                            },
                        }),
                        "edit" => Action::ManagementEdit {
                            area: Area::Scheduled,
                            id: Some(value(&mut args)?),
                        },
                        "set" => Action::ManagementSet {
                            area: Area::Scheduled,
                            id: Some(value(&mut args)?),
                            path: value(&mut args)?.into(),
                        },
                        "add" => Action::ManagementAdd {
                            area: Area::Scheduled,
                            path: value(&mut args)?.into(),
                        },
                        command @ ("remove" | "run" | "history") => {
                            let id = value(&mut args)?;
                            let action = match command {
                                "remove" => ManagementAction::Remove { id, source: None },
                                "run" => ManagementAction::Run {
                                    id,
                                    source: None,
                                    document: None,
                                    seed: None,
                                },
                                _ => ManagementAction::Inspect { id, source: None },
                            };
                            Action::Management(ManagementRequest {
                                area: Area::Scheduled,
                                action,
                            })
                        }
                        _ => {
                            return Err("Use scheduled list, enable ID, disable ID, edit ID, set ID PATH, add PATH, remove ID, run ID or history ID".into());
                        }
                    };
                }
                "workflow" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    let verb = value(&mut args)?;
                    options.action = match verb.as_str() {
                        "list" => Action::Management(ManagementRequest {
                            area: Area::Workflow,
                            action: ManagementAction::List,
                        }),
                        command @ ("enable" | "disable") => Action::Management(ManagementRequest {
                            area: Area::Workflow,
                            action: ManagementAction::Toggle {
                                id: value(&mut args)?,
                                source: None,
                                enabled: command == "enable",
                            },
                        }),
                        "edit" => Action::ManagementEdit {
                            area: Area::Workflow,
                            id: Some(value(&mut args)?),
                        },
                        "set" => Action::ManagementSet {
                            area: Area::Workflow,
                            id: Some(value(&mut args)?),
                            path: value(&mut args)?.into(),
                        },
                        "add" => Action::ManagementAdd {
                            area: Area::Workflow,
                            path: value(&mut args)?.into(),
                        },
                        "start" => Action::ManagementStart {
                            area: Area::Workflow,
                            id: value(&mut args)?,
                            path: args.next().map(Into::into),
                        },
                        "history" => Action::Management(ManagementRequest {
                            area: Area::Workflow,
                            action: ManagementAction::Inspect {
                                id: value(&mut args)?,
                                source: None,
                            },
                        }),
                        "control" => Action::WorkflowControl {
                            run_id: value(&mut args)?,
                            action: value(&mut args)?,
                        },
                        _ => {
                            return Err(
                                "Use workflow list, enable NAME, disable NAME, edit NAME, set NAME PATH, add PATH, start NAME [PATH], history NAME or control RUN_ID pause|resume|stop"
                                    .into(),
                            );
                        }
                    };
                }
                "permissions" if matches!(options.action, Action::Chat) => {
                    use crate::model::session::{Area, ManagementAction, ManagementRequest};
                    let verb = value(&mut args)?;
                    options.action = match verb.as_str() {
                        "list" => Action::Management(ManagementRequest {
                            area: Area::Permissions,
                            action: ManagementAction::List,
                        }),
                        "add" => Action::ManagementAdd {
                            area: Area::Permissions,
                            path: value(&mut args)?.into(),
                        },
                        "remove" => Action::Management(ManagementRequest {
                            area: Area::Permissions,
                            action: ManagementAction::Remove {
                                id: value(&mut args)?,
                                source: None,
                            },
                        }),
                        _ => {
                            return Err("Use permissions list, permissions add PATH or permissions remove 'DECISION MATCH COMMAND'".into());
                        }
                    };
                }
                "recording" if matches!(options.action, Action::Chat) => {
                    let enabled = match args.peek().cloned().as_deref() {
                        Some("on") => {
                            args.next();
                            Some(true)
                        }
                        Some("off") => {
                            args.next();
                            Some(false)
                        }
                        Some(other) if !other.starts_with('-') => {
                            return Err(format!("Use recording [on|off], not {other:?}").into());
                        }
                        _ => None,
                    };
                    options.action = Action::Recording { enabled };
                }
                "share" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Share(args.by_ref().collect());
                    break;
                }
                "web" if matches!(options.action, Action::Chat) => {
                    options.action = Action::Web {
                        port: None,
                        open_browser: true,
                        off: false,
                    };
                }
                "install"
                    if matches!(
                        options.action,
                        Action::Web {
                            port: None,
                            open_browser: true,
                            off: false
                        }
                    ) =>
                {
                    options.action = Action::WebInstall;
                }
                "--port" if matches!(options.action, Action::Web { .. }) => {
                    let value = value(&mut args)?;
                    if let Action::Web { port, .. } = &mut options.action {
                        *port = Some(
                            value
                                .parse()
                                .map_err(|_| format!("Invalid port: {value}"))?,
                        );
                    }
                }
                "--no-open" if matches!(options.action, Action::Web { .. }) => {
                    if let Action::Web { open_browser, .. } = &mut options.action {
                        *open_browser = false;
                    }
                }
                "--off" if matches!(options.action, Action::Web { .. }) => {
                    if let Action::Web { off, .. } = &mut options.action {
                        *off = true;
                    }
                }
                "daemon" if matches!(options.action, Action::Chat) => {
                    options.action = match value(&mut args)?.as_str() {
                        "start" => Action::DaemonStart,
                        "stop" => Action::DaemonStop,
                        "vacuum" => Action::DaemonVacuum { database: None },
                        "migrate" => Action::DaemonMigrate { database: None },
                        _ => {
                            return Err(
                                "Use daemon start, daemon stop, daemon vacuum [--database PATH] or daemon migrate [--database PATH]"
                                    .into(),
                            );
                        }
                    };
                }
                "login" | "account" | "logout" | "models"
                    if matches!(options.action, Action::Chat) =>
                {
                    let provider = match args.peek().map(String::as_str) {
                        Some("-h" | "--help") => {
                            options.action = Action::Help;
                            return Ok(options);
                        }
                        Some(next) if !next.starts_with('-') => Some(value(&mut args)?),
                        _ => None,
                    };
                    if arg == "login" {
                        options.action = Action::Login(provider);
                    } else {
                        let provider = provider.ok_or_else(|| format!("{arg} requires a value"))?;
                        if arg == "account" {
                            options.action = Action::Account(provider);
                        } else if arg == "logout" {
                            options.action = Action::Logout(provider);
                        } else {
                            use crate::model::session::{
                                Area, ManagementAction, ManagementRequest,
                            };
                            match args.peek().cloned().as_deref() {
                                Some("enable" | "disable") => {
                                    let enabled = value(&mut args)? == "enable";
                                    options.action = Action::Management(ManagementRequest {
                                        area: Area::Models {
                                            provider_id: provider.clone(),
                                        },
                                        action: ManagementAction::Toggle {
                                            id: value(&mut args)?,
                                            source: None,
                                            enabled,
                                        },
                                    });
                                }
                                Some("edit") => {
                                    args.next();
                                    options.action = Action::ManagementEdit {
                                        area: Area::Models {
                                            provider_id: provider.clone(),
                                        },
                                        id: Some(value(&mut args)?),
                                    };
                                }
                                Some("set") => {
                                    args.next();
                                    options.action = Action::ManagementSet {
                                        area: Area::Models {
                                            provider_id: provider.clone(),
                                        },
                                        id: Some(value(&mut args)?),
                                        path: value(&mut args)?.into(),
                                    };
                                }
                                Some("add") => {
                                    args.next();
                                    options.action = Action::ManagementAdd {
                                        area: Area::Models {
                                            provider_id: provider.clone(),
                                        },
                                        path: value(&mut args)?.into(),
                                    };
                                }
                                Some(verb @ ("remove" | "inspect")) => {
                                    args.next();
                                    let id = value(&mut args)?;
                                    let action = if verb == "remove" {
                                        ManagementAction::Remove { id, source: None }
                                    } else {
                                        ManagementAction::Inspect { id, source: None }
                                    };
                                    options.action = Action::Management(ManagementRequest {
                                        area: Area::Models {
                                            provider_id: provider.clone(),
                                        },
                                        action,
                                    });
                                }
                                _ => options.action = Action::Models(provider),
                            }
                        }
                    }
                }
                _ if options.client_secret => {
                    return Err(
                        "Use --client-secret without a value; enter the secret at the hidden prompt"
                            .into(),
                    );
                }
                _ if arg == "--migrate-prompt-references" => {
                    return Err(
                        "Use --migrate-prompt-references as dimcode's first argument".into(),
                    );
                }
                _ => return Err(format!("Unknown argument: {arg}; use --help").into()),
            }
        }
        if let Some(source) = source {
            if let Action::Migration(command) = &mut options.action {
                command.source = Some(PathBuf::from(source));
            } else if matches!(options.action, Action::McpImport(_)) {
                match source.as_str() {
                    "user" | "project" => options.mcp_source = Some(source),
                    other => {
                        return Err(format!(
                            "--source is user or project for mcp import, not {other}"
                        )
                        .into());
                    }
                }
            } else if names_one_mcp_entry(&options.action) {
                if crate::client::mcp::source(&source).is_none() {
                    return Err(format!("--source is user, project or plugin, not {source}").into());
                }
                options.mcp_source = Some(source);
            } else {
                return Err(
                    "--source requires migration, mcp import or an mcp command that names one entry"
                        .into(),
                );
            }
        }
        if let Action::McpImport(import) = &options.action {
            let selection =
                !(import.replace.is_empty() && import.rename.is_empty() && import.only.is_empty());
            if import.discover {
                if import.path.is_some() || import.from.is_some() {
                    return Err("Use one of PATH, --from ID and --discover".into());
                }
                if import.yes || selection {
                    return Err("--discover takes no --yes, --replace, --rename or --only".into());
                }
                if options.mcp_source.is_some() {
                    return Err("--source is for mcp import PATH or --from".into());
                }
            } else {
                if import.path.is_some() == import.from.is_some() {
                    return Err("Use one of PATH, --from ID or --discover".into());
                }
                if !import.yes && selection {
                    return Err("--replace, --rename and --only require mcp import --yes".into());
                }
            }
        }
        if options
            .prompt
            .as_ref()
            .is_some_and(|text| text.trim().is_empty())
            && options.images.is_empty()
        {
            return Err("Prompt cannot be empty".into());
        }
        if options.home.as_os_str().is_empty() {
            return Err("Set --home PATH when the user home environment variable is absent".into());
        }
        if matches!(options.action, Action::Chat | Action::Tui | Action::Exec) {
            options.read_startup(autocompact.take())?;
        }
        if options
            .effort
            .as_ref()
            .is_some_and(|effort| effort.is_empty() || effort.trim() != effort)
        {
            return Err("--effort / DIM_EFFORT_LEVEL must be a nonempty effort name without surrounding whitespace".into());
        }
        if options.provider.is_some() && options.model.is_none() {
            return Err("--provider requires --model or DIM_MODEL".into());
        }
        let model_is_chat_option =
            options.model.is_some() && !matches!(options.action, Action::Realtime { .. });
        if !matches!(options.action, Action::Chat | Action::Tui | Action::Exec)
            && (options.prompt.is_some()
                || options.resume.is_some()
                || model_is_chat_option
                || options.effort.is_some()
                || autocompact.is_some()
                || options.permission.is_some()
                || options.worktree
                || options.worktree_base.is_some()
                || options.worktree_branch.is_some()
                || !options.envs.is_empty())
        {
            return Err("Commands cannot be combined with chat options".into());
        }
        if !options.envs.is_empty() && options.resume.is_some() {
            return Err("--env creates a new Session and cannot be combined with --resume".into());
        }
        if (options.worktree_base.is_some() || options.worktree_branch.is_some())
            && !options.worktree
        {
            return Err("--worktree-base and --worktree-branch require --worktree".into());
        }
        if options.worktree && options.resume.is_some() {
            return Err(
                "--worktree creates a new Session and cannot be combined with --resume".into(),
            );
        }
        if options.json
            && !matches!(
                &options.action,
                Action::Exec
                    | Action::Migration(_)
                    | Action::Modality(_)
                    | Action::Worktree(_)
                    | Action::Env(_)
            )
            && !matches!(
                &options.action,
                Action::Plugin { method, .. }
                    if matches!(method.as_str(), "plugin.slots" | "plugin.check")
            )
        {
            return Err(
                "--json requires exec, migration, a modality command or a worktree command".into(),
            );
        }
        let images_for_tui = matches!(options.action, Action::Tui) && options.prompt.is_some();
        if !options.images.is_empty() && !matches!(options.action, Action::Exec) && !images_for_tui
        {
            return Err("--image requires exec or tui -p".into());
        }
        if options.images.len() > crate::media::attachments::MAX_IMAGES {
            return Err("At most 20 images may be submitted".into());
        }
        if matches!(options.action, Action::Export { .. }) && !export_format {
            return Err("session export requires --format markdown|json".into());
        }
        if let Action::SessionRename { title, clear, .. } = &options.action
            && (title.is_some() == *clear
                || title
                    .as_deref()
                    .is_some_and(|title| title.trim().is_empty()))
        {
            return Err(
                "Use session rename SESSION TITLE or session rename SESSION --clear".into(),
            );
        }
        if let Action::SessionCleanup {
            older_than, keep, ..
        } = &options.action
            && older_than.is_some() == keep.is_some()
        {
            return Err(
                "Use session cleanup --older-than DURATION or session cleanup --keep N".into(),
            );
        }
        if let Action::Worktree(crate::commands::worktree::Command::Prune {
            older_than, keep, ..
        }) = &options.action
            && older_than.is_some() == keep.is_some()
        {
            return Err(crate::commands::worktree::SELECTOR_USAGE.into());
        }
        if options.clear_preferences.is_some()
            && (!matches!(options.action, Action::Models(_)) || options.refresh)
        {
            return Err("--clear-preferences requires models PROVIDER and cannot be combined with --refresh".into());
        }
        if options.refresh && !matches!(options.action, Action::Models(_)) {
            return Err("--refresh requires the models command".into());
        }
        if options.set_limits.is_some() && options.set_missing_limits {
            return Err("Use --set-limits MODEL or --set-missing-limits, not both".into());
        }
        if (options.set_limits.is_some() || options.set_missing_limits)
            && (!matches!(options.action, Action::Models(_))
                || options.refresh
                || options.clear_preferences.is_some())
        {
            return Err("--set-limits and --set-missing-limits require models PROVIDER and cannot be combined with --refresh or --clear-preferences".into());
        }
        if options.set_limits.is_some() || options.set_missing_limits {
            if options.context_window.is_none() || options.max_output_tokens.is_none() {
                return Err("--set-limits and --set-missing-limits require --context-window and --max-output-tokens".into());
            }
        } else if options.context_window.is_some() || options.max_output_tokens.is_some() {
            return Err(
                "--context-window and --max-output-tokens require --set-limits or --set-missing-limits"
                    .into(),
            );
        }
        if (options.no_browser || options.client_secret)
            && !matches!(options.action, Action::McpLogin(_))
        {
            return Err("--no-browser and --client-secret require mcp login ID".into());
        }
        if (!matches!(options.action, Action::Login(_) | Action::Acp { .. })
            && options.directory.is_some())
            || (!matches!(options.action, Action::Login(_)) && options.device)
        {
            return Err("Login options require the login command".into());
        }
        if options.named_target.is_some() && options.cwd_explicit && options.endpoint.is_none() {
            let path = std::mem::replace(&mut options.cwd, std::env::current_dir()?);
            options.remote_workspace = Some(path.to_string_lossy().into_owned());
        }
        options.cwd = std::fs::canonicalize(options.cwd)?;
        if !options.cwd.is_dir() {
            return Err("--cwd must name a directory".into());
        }
        if matches!(options.action, Action::DaemonStop) {
            return Ok(options);
        }
        if let Some(path) = &mut options.server {
            *path = std::fs::canonicalize(&*path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    format!("{SERVER_REQUIREMENT}; {} does not exist", path.display())
                } else {
                    format!("{SERVER_REQUIREMENT}; {}: {error}", path.display())
                }
            })?;
            if !path.is_file() {
                return Err(format!(
                    "{SERVER_REQUIREMENT}; {} is not a regular file",
                    path.display()
                )
                .into());
            }
        }
        if let Some(path) = &mut options.model_config {
            *path = std::fs::canonicalize(&*path)?;
            if !path.is_file() {
                return Err("--model-config must name a regular file".into());
            }
        }
        Ok(options)
    }

    fn read_startup(&mut self, mut autocompact: Option<String>) -> Result<()> {
        if self.model.is_none() {
            self.model = startup_env("DIM_MODEL")?;
        }
        if self.effort.is_none() {
            self.effort = startup_env("DIM_EFFORT_LEVEL")?;
        }
        if autocompact.is_none() {
            autocompact = startup_env("DIM_AUTO_COMPACT_WINDOW")?;
        }
        if self
            .model
            .as_ref()
            .is_some_and(|model| model.is_empty() || model.trim() != model)
        {
            return Err(
                "--model / DIM_MODEL must be a nonempty model ID without surrounding whitespace"
                    .into(),
            );
        }
        let base_url = startup_env("DIM_BASE_URL")?;
        let api_format = startup_env("DIM_API_FORMAT")?;
        let api_key = startup_env("DIM_API_KEY")?;
        let auth_token = startup_env("DIM_AUTH_TOKEN")?;
        let headers = startup_env("DIM_CUSTOM_HEADERS")?;
        let mut startup = serde_json::json!({});
        match (base_url, api_format) {
            (Some(base_url), Some(api_format)) => {
                if self.provider.is_some() || self.model_config.is_some() {
                    return Err(
                        "Direct startup conflicts with --provider and --model-config".into(),
                    );
                }
                if self.model.is_none() && self.resume.is_none() {
                    return Err(
                        "Direct startup requires --model or DIM_MODEL for a new Session".into(),
                    );
                }
                let url = url::Url::parse(&base_url)
                    .map_err(|_| "DIM_BASE_URL must be an HTTP(S) base URL")?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || base_url.trim() != base_url
                    || base_url.bytes().any(|byte| byte.is_ascii_control())
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err("DIM_BASE_URL must be an HTTP(S) base URL without credentials, query or fragment".into());
                }
                if !matches!(
                    api_format.as_str(),
                    "anthropic"
                        | "openai-chat"
                        | "openai-responses"
                        | "openai-compatible"
                        | "gemini"
                        | "xai"
                        | "xai-responses"
                ) {
                    return Err("DIM_API_FORMAT must be anthropic, openai-chat, openai-responses, openai-compatible, gemini, xai or xai-responses".into());
                }
                if api_key.is_some() && auth_token.is_some() {
                    return Err("DIM_API_KEY and DIM_AUTH_TOKEN are mutually exclusive".into());
                }
                let generated_auth = if auth_token.is_some() {
                    Some("authorization")
                } else if api_key.is_some() {
                    Some(match api_format.as_str() {
                        "anthropic" => "x-api-key",
                        "gemini" => "x-goog-api-key",
                        _ => "authorization",
                    })
                } else {
                    None
                };
                let mut connection = serde_json::json!({"baseUrl":base_url,"apiFormat":api_format});
                for (name, value) in [("apiKey", api_key), ("authToken", auth_token)] {
                    if let Some(value) = value {
                        reqwest::header::HeaderValue::from_str(&value)
                            .map_err(|_| "Invalid startup credential header value")?;
                        connection[name] = serde_json::json!(value);
                    }
                }
                if let Some(headers) = headers {
                    let mut parsed = serde_json::Map::new();
                    for line in headers.lines() {
                        let (name, value) = line
                            .split_once(':')
                            .ok_or("DIM_CUSTOM_HEADERS requires one Name: Value per line")?;
                        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                            .map_err(|_| "Invalid DIM_CUSTOM_HEADERS name")?;
                        let value = value.trim_matches([' ', '\t']);
                        reqwest::header::HeaderValue::from_str(value)
                            .map_err(|_| "Invalid DIM_CUSTOM_HEADERS value")?;
                        if generated_auth == Some(name.as_str()) {
                            return Err(
                                "DIM_CUSTOM_HEADERS conflicts with generated authentication".into(),
                            );
                        }
                        if parsed
                            .insert(name.to_string(), serde_json::json!(value))
                            .is_some()
                        {
                            return Err("DIM_CUSTOM_HEADERS contains a repeated header name".into());
                        }
                    }
                    connection["headers"] = serde_json::Value::Object(parsed);
                }
                startup["connection"] = connection;
            }
            (None, None) => {
                if api_key.is_some() || auth_token.is_some() || headers.is_some() {
                    return Err("DIM_API_KEY, DIM_AUTH_TOKEN and DIM_CUSTOM_HEADERS require DIM_BASE_URL and DIM_API_FORMAT".into());
                }
            }
            _ => return Err("Direct startup requires both DIM_BASE_URL and DIM_API_FORMAT".into()),
        }
        for (env, field) in [
            ("DIM_MAX_CONTEXT_TOKENS", "contextWindow"),
            ("DIM_MAX_OUTPUT_TOKENS", "maxOutputTokens"),
        ] {
            if let Some(value) = startup_env(env)? {
                startup[field] = serde_json::json!(parse_limit(env, &value)?);
            }
        }
        if let Some(value) = &autocompact {
            startup["autoCompactWindow"] = if value == "auto" {
                serde_json::json!("auto")
            } else if let Some(digits) = value.strip_suffix('%') {
                let percent: f64 = digits.parse().map_err(|_| {
                    "--autocompact / DIM_AUTO_COMPACT_WINDOW percentage must be a positive number of at most 100"
                })?;
                if !percent.is_finite() || percent <= 0.0 || percent > 100.0 {
                    return Err("--autocompact / DIM_AUTO_COMPACT_WINDOW percentage must be a positive number of at most 100".into());
                }
                serde_json::json!(value)
            } else {
                let (digits, multiplier) = match value.as_bytes().last() {
                    Some(b'k' | b'K') => (&value[..value.len() - 1], 1_000),
                    Some(b'm' | b'M') => (&value[..value.len() - 1], 1_000_000),
                    _ => (value.as_str(), 1),
                };
                let tokens = parse_limit("--autocompact / DIM_AUTO_COMPACT_WINDOW", digits)?
                    .checked_mul(multiplier)
                    .filter(|n| *n <= dim_agent_types::JS_MAX_SAFE_INTEGER)
                    .ok_or("--autocompact / DIM_AUTO_COMPACT_WINDOW is too large")?;
                serde_json::json!(tokens)
            };
        }
        if self.model_config.is_some() {
            if self.model.is_some() && self.provider.is_none() {
                return Err("--model / DIM_MODEL requires --provider when used with --model-config; select the configured Provider explicitly or omit the model override".into());
            }
            if self.effort.is_some() {
                return Err("--effort / DIM_EFFORT_LEVEL require a product Provider catalog with capability declarations and cannot be used with --model-config; configure the API-key model's generation settings in --model-config instead".into());
            }
            if startup.as_object().is_some_and(|o| !o.is_empty()) {
                return Err("--autocompact / DIM_AUTO_COMPACT_WINDOW, DIM_MAX_CONTEXT_TOKENS and DIM_MAX_OUTPUT_TOKENS require the product Provider and cannot be used with --model-config; omit these startup controls or use a product Provider".into());
            }
        } else if self.model.is_some()
            || self.effort.is_some()
            || startup.as_object().is_some_and(|o| !o.is_empty())
        {
            self.startup = Some(startup);
        }
        Ok(())
    }

    pub(crate) fn creation_startup(&self, params: &mut serde_json::Value) {
        if let Some(model) = &self.model {
            params["model"] = serde_json::json!({"modelId":model});
            if let Some(provider) = &self.provider {
                params["model"]["provider"] = serde_json::json!(provider);
            }
        }
        if let Some(startup) = &self.startup {
            params["startup"] = startup.clone();
        }
    }

    pub(crate) fn creation_preferences(&self) -> Option<serde_json::Value> {
        let effort = self.effort.as_ref()?;
        Some(serde_json::json!({"reasoningEffort":effort}))
    }

    pub(crate) fn creation_worktree(&self) -> Option<serde_json::Value> {
        if !self.worktree {
            return None;
        }
        let mut request = serde_json::Map::new();
        if let Some(base) = &self.worktree_base {
            request.insert("base".into(), serde_json::json!(base));
        }
        if let Some(branch) = &self.worktree_branch {
            request.insert("branch".into(), serde_json::json!(branch));
        }
        Some(serde_json::Value::Object(request))
    }
}

fn startup_env(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) if value.is_empty() => Err(format!("{name} must not be empty").into()),
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(format!("{name} must be valid Unicode").into())
        }
    }
}

impl Options {
    pub fn launch_dir(&self) -> &Path {
        &self.cwd
    }

    pub fn resolve_workspace(&mut self) -> Result<()> {
        self.workspace = self
            .names_workspace()
            .then(|| match &self.remote_workspace {
                Some(path) => Ok(Workspace(path.clone())),
                None => Workspace::resolve(&self.cwd),
            })
            .transpose()?;
        Ok(())
    }

    pub(crate) fn local_workspace(&self) -> String {
        self.cwd.to_string_lossy().into_owned()
    }
    pub(crate) fn select_workspace(&mut self, path: String, endpoint: Option<PathBuf>) {
        self.endpoint = endpoint;
        self.set_workspace_path(path);
        self.resume = None;
        self.prompt = None;
        self.images.clear();
        self.worktree = false;
        self.worktree_branch = None;
        self.worktree_base = None;
        self.envs.clear();
        self.startup = None;
        self.model = None;
        self.permission = None;
        self.effort = None;
    }

    pub(crate) fn set_workspace_path(&mut self, path: String) {
        self.remote_workspace = self.endpoint.as_ref().map(|_| path.clone());
        self.workspace = Some(Workspace(path));
    }

    pub fn workspace(&self) -> &Workspace {
        self.workspace
            .as_ref()
            .expect("a command that names the workspace resolved it")
    }

    pub fn named_workspace(&self) -> Option<&str> {
        self.workspace.as_ref().map(Workspace::as_str)
    }

    fn names_workspace(&self) -> bool {
        match &self.action {
            Action::Chat => self.resume.is_none() || self.prompt.is_none(),
            Action::Tui => true,
            Action::Exec => self.resume.is_none(),
            Action::McpList
            | Action::McpLogin(_)
            | Action::McpLogout(_)
            | Action::McpEnable { .. }
            | Action::McpDisconnect(_)
            | Action::McpImport(_) => true,
            Action::Management(request) => request.area.names_workspace(),
            Action::ManagementEdit { area, .. }
            | Action::ManagementSet { area, .. }
            | Action::ManagementAdd { area, .. }
            | Action::ManagementStart { area, .. } => area.names_workspace(),
            Action::Modality(_)
            | Action::Prompt(_)
            | Action::Settings(_)
            | Action::Env(_)
            | Action::WorkflowControl { .. }
            | Action::Realtime { .. }
            | Action::Migration(_)
            | Action::Import(_)
            | Action::Acp { .. }
            | Action::Export { .. }
            | Action::SessionRename { .. }
            | Action::SessionDelete { .. }
            | Action::SessionCleanup { .. }
            | Action::Worktree(_)
            | Action::Timeline { .. }
            | Action::DaemonVacuum { .. }
            | Action::DaemonMigrate { .. }
            | Action::Login(_)
            | Action::Account(_)
            | Action::Logout(_)
            | Action::Models(_)
            | Action::Recording { .. }
            | Action::Plugin { .. }
            | Action::RuntimeList
            | Action::RuntimeInstall(_)
            | Action::RuntimeConfig { .. }
            | Action::Update { .. }
            | Action::DaemonStart
            | Action::DaemonStop
            | Action::Web { .. }
            | Action::Share(_)
            | Action::WebInstall
            | Action::DefaultTerminalMode { .. }
            | Action::Help
            | Action::AcpHelp
            | Action::Version => false,
        }
    }
}

fn names_one_mcp_entry(action: &Action) -> bool {
    use crate::model::session::{Area, ManagementAction};
    match action {
        Action::McpLogin(_)
        | Action::McpLogout(_)
        | Action::McpDisconnect(_)
        | Action::McpEnable { .. } => true,
        Action::ManagementEdit { area, .. } | Action::ManagementSet { area, .. } => {
            area == &Area::Mcp
        }
        Action::Management(request) => {
            request.area == Area::Mcp
                && matches!(
                    request.action,
                    ManagementAction::Remove { .. }
                        | ManagementAction::Run { .. }
                        | ManagementAction::Inspect { .. }
                )
        }
        _ => false,
    }
}

fn parse_limit(flag: &str, value: &str) -> Result<u64> {
    let limit: u64 = value
        .parse()
        .map_err(|_| format!("{flag} must be a positive integer"))?;
    if limit == 0 || limit > dim_agent_types::JS_MAX_SAFE_INTEGER {
        return Err(
            format!("{flag} must be a positive integer of at most 9007199254740991").into(),
        );
    }
    Ok(limit)
}

fn parse_age(value: &str) -> Result<std::time::Duration> {
    const USAGE: &str = "--older-than takes a number and a unit d, h or m, such as 30d";
    let mut chars = value.chars();
    let unit = match chars.next_back() {
        Some('d') => 86_400,
        Some('h') => 3_600,
        Some('m') => 60,
        _ => return Err(USAGE.into()),
    };
    let count: u64 = chars.as_str().parse().map_err(|_| USAGE)?;
    let seconds = count
        .checked_mul(unit)
        .ok_or("--older-than is too large to measure")?;
    Ok(std::time::Duration::from_secs(seconds))
}

fn parse_count(flag: &str, value: &str) -> Result<usize> {
    value
        .parse()
        .map_err(|_| format!("{flag} must be a whole number").into())
}

pub fn default_home() -> PathBuf {
    let directory = match crate::commands::update::channel(env!("CARGO_PKG_VERSION")) {
        "alpha" => ".dimcode-alpha",
        "nightly" => ".dimcode-nightly",
        _ => ".dimcode",
    };
    std::env::var_os("DIMCODE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(directory))
                .unwrap_or_default()
        })
}

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn named_target_keeps_workspace_validation_on_the_target_in_both_argument_orders() {
        let home = tempfile::tempdir().unwrap();
        let target_dir = home.path().join("only-on-target");
        let target_dir = target_dir.to_str().unwrap();
        for flags in [
            ["--cwd", target_dir, "--target", "office"],
            ["--target", "office", "--cwd", target_dir],
        ] {
            let args = ["--home", home.path().to_str().unwrap()]
                .into_iter()
                .chain(flags)
                .map(str::to_owned);
            let options = Options::parse(args).unwrap();
            assert_eq!(options.remote_workspace.as_deref(), Some(target_dir));
            assert_eq!(
                options.launch_dir(),
                std::env::current_dir().unwrap().canonicalize().unwrap()
            );
        }
    }

    #[test]
    fn parsed_commands_resolve_only_workspaces_their_requests_name() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let document = home.path().join("job.json");
        std::fs::write(&document, "{}").unwrap();
        let document = document.to_str().unwrap();
        let cases = [
            (vec!["scheduled", "list"], None, false),
            (vec!["scheduled", "enable", "job-1"], None, false),
            (vec!["scheduled", "disable", "job-1"], None, false),
            (vec!["scheduled", "edit", "job-1"], None, false),
            (vec!["scheduled", "set", "job-1", document], None, false),
            (vec!["scheduled", "add", document], None, false),
            (vec!["scheduled", "remove", "job-1"], None, false),
            (vec!["scheduled", "run", "job-1"], None, false),
            (vec!["scheduled", "history", "job-1"], None, false),
            (
                vec!["exec", "resume", "session", "-p", "continue"],
                None,
                false,
            ),
            (
                vec!["exec", "--resume", "session", "-p", "continue"],
                None,
                false,
            ),
            (vec!["--resume", "session", "-p", "continue"], None, false),
            (vec!["--resume", "session"], Some("continue"), false),
            (vec!["--version"], None, false),
            (vec!["--resume", "session"], None, true),
            (vec!["-p", "start"], None, true),
            (vec!["exec", "-p", "start"], None, true),
            (vec!["tui"], None, true),
            (vec!["mcp", "list"], None, true),
            (vec!["mcp", "login", "docs"], None, true),
            (vec!["mcp", "logout", "docs"], None, true),
            (vec!["mcp", "enable", "docs"], None, true),
            (vec!["mcp", "disconnect", "docs"], None, true),
            (vec!["mcp", "import", "document.json"], None, true),
            (vec!["mcp", "edit", "docs"], None, true),
            (vec!["skills", "list"], None, true),
            (vec!["hooks", "list"], None, true),
            (vec!["hooks", "set", document], None, true),
            (vec!["workflow", "list"], None, true),
            (vec!["workflow", "start", "job"], None, true),
            (vec!["realtime"], None, false),
            (vec!["realtime", "--operation", "transcribe"], None, false),
            (
                vec!["realtime", "--model", "step-plan/stepaudio-2.5-realtime"],
                None,
                false,
            ),
        ];
        for (arguments, piped, names_workspace) in cases {
            let args = ["--home", directory, "--cwd", directory]
                .into_iter()
                .chain(arguments.iter().copied())
                .map(str::to_owned);
            let mut options =
                Options::parse(args).unwrap_or_else(|error| panic!("{arguments:?}: {error}"));
            if let Some(prompt) = piped {
                assert!(options.prompt.is_none(), "{arguments:?}");
                options.prompt = Some(prompt.to_owned());
            }
            options
                .resolve_workspace()
                .unwrap_or_else(|error| panic!("{arguments:?}: {error}"));
            assert_eq!(
                options.named_workspace(),
                names_workspace.then_some(directory),
                "{arguments:?}"
            );
            assert_eq!(options.launch_dir(), Path::new(directory));
        }
    }

    #[test]
    fn realtime_takes_one_operation_and_one_model() {
        let parse = |arguments: &[&str]| {
            Options::parse(arguments.iter().map(|argument| (*argument).to_owned()))
        };
        let options = parse(&["realtime"]).unwrap();
        assert!(
            matches!(options.action, Action::Realtime { operation: None }),
            "{:?}",
            options.action
        );
        let options = parse(&["realtime", "--operation", "transcribe"]).unwrap();
        let Action::Realtime { operation } = &options.action else {
            panic!("{:?}", options.action);
        };
        assert_eq!(operation.as_deref(), Some("transcribe"));
        let options = parse(&["realtime", "--model", "step-plan/stepaudio-2.5-realtime"]).unwrap();
        assert!(
            matches!(options.action, Action::Realtime { operation: None }),
            "{:?}",
            options.action
        );
        assert_eq!(
            options.model.as_deref(),
            Some("step-plan/stepaudio-2.5-realtime")
        );
        let error = parse(&["--operation", "transcribe"]).err().unwrap();
        assert!(
            error.to_string().contains("--operation") && error.to_string().contains("realtime"),
            "the refusal names the flag and the command it belongs to: {error}"
        );
        let error = parse(&["realtime", "--operation", "voice", "--operation", "voice"])
            .err()
            .unwrap();
        let refusal = error.to_string();
        assert!(
            refusal.contains("--operation") && refusal.contains("once"),
            "a duplicate refuses by naming the flag and asking for one: {refusal}"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_workspace_that_is_not_utf8_is_refused() {
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/dim-\xff-work"))
        };
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_wide(&[0xd800]))
        };
        let error = Workspace::resolve(&path).unwrap_err();
        assert!(
            error.to_string().ends_with("must be valid UTF-8"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn every_mcp_command_that_names_one_entry_takes_a_source() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let patch = home.path().join("patch.json");
        std::fs::write(&patch, "{}").unwrap();
        let patch = patch.to_str().unwrap();
        let parse = |arguments: &[&str]| {
            let args = ["--home", directory, "--cwd", directory]
                .into_iter()
                .chain(arguments.iter().copied())
                .map(str::to_owned);
            Options::parse(args)
        };
        for arguments in [
            vec!["mcp", "remove", "docs", "--source", "project"],
            vec!["mcp", "edit", "docs", "--source", "project"],
            vec!["mcp", "set", "docs", patch, "--source", "project"],
            vec!["mcp", "test", "docs", "--source", "project"],
            vec!["mcp", "inspect", "docs", "--source", "project"],
            vec!["mcp", "disconnect", "docs", "--source", "project"],
            vec!["mcp", "login", "docs", "--source", "project"],
            vec!["mcp", "logout", "docs", "--source", "project"],
            vec!["mcp", "enable", "docs", "--source", "project"],
            vec!["mcp", "disable", "docs", "--source", "project"],
            vec!["--source", "user", "mcp", "remove", "docs"],
        ] {
            let options =
                parse(&arguments).unwrap_or_else(|error| panic!("{arguments:?}: {error}"));
            assert!(
                matches!(options.mcp_source.as_deref(), Some("project" | "user")),
                "{arguments:?}"
            );
        }
        for arguments in [
            vec!["mcp", "list", "--source", "user"],
            vec!["mcp", "add", patch, "--source", "user"],
        ] {
            assert!(parse(&arguments).is_err(), "{arguments:?}");
        }
        for arguments in [
            vec!["mcp", "import", patch, "--source", "user"],
            vec!["mcp", "import", patch, "--source", "project", "--yes"],
        ] {
            let options =
                parse(&arguments).unwrap_or_else(|error| panic!("{arguments:?}: {error}"));
            assert!(
                matches!(options.mcp_source.as_deref(), Some("project" | "user")),
                "{arguments:?}"
            );
        }
        assert!(parse(&["mcp", "import", patch, "--source", "plugin"]).is_err());
        assert!(parse(&["mcp", "remove", "docs", "--source", "workspace"]).is_err());
        let options = parse(&["migration", "run", "--source", directory]).unwrap();
        match options.action {
            Action::Migration(command) => {
                assert_eq!(command.source, Some(PathBuf::from(directory)));
            }
            other => panic!("expected a migration, not {other:?}"),
        }
    }

    #[test]
    fn mcp_import_takes_its_selection_flags_with_yes() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let parse = |arguments: &[&str]| {
            let args = ["--home", directory, "--cwd", directory]
                .into_iter()
                .chain(arguments.iter().copied())
                .map(str::to_owned);
            Options::parse(args)
        };
        let options = parse(&[
            "mcp",
            "import",
            "document.json",
            "--yes",
            "--source",
            "project",
            "--replace",
            "docs",
            "--rename",
            "notes=notes2",
            "--only",
            "docs",
        ])
        .unwrap();
        assert_eq!(options.mcp_source.as_deref(), Some("project"));
        match options.action {
            Action::McpImport(import) => {
                assert_eq!(import.path.as_deref(), Some("document.json"));
                assert!(!import.discover);
                assert!(import.from.is_none());
                assert!(import.yes);
                assert_eq!(import.replace, ["docs"]);
                assert_eq!(import.rename, [("notes".to_owned(), "notes2".to_owned())]);
                assert_eq!(import.only, ["docs"]);
            }
            other => panic!("expected an import, not {other:?}"),
        }
        for arguments in [
            vec!["mcp", "import", "document.json", "--replace", "docs"],
            vec!["mcp", "import", "document.json", "--rename", "notes=notes2"],
            vec!["mcp", "import", "document.json", "--only", "docs"],
            vec!["mcp", "import", "document.json", "--rename", "notes"],
            vec![
                "mcp",
                "import",
                "document.json",
                "--yes",
                "--rename",
                "=notes2",
            ],
        ] {
            assert!(parse(&arguments).is_err(), "{arguments:?}");
        }
    }

    #[test]
    fn mcp_import_takes_exactly_one_source() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let parse = |arguments: &[&str]| {
            let args = ["--home", directory, "--cwd", directory]
                .into_iter()
                .chain(arguments.iter().copied())
                .map(str::to_owned);
            Options::parse(args)
        };
        let options = parse(&["mcp", "import", "--discover"]).unwrap();
        match options.action {
            Action::McpImport(import) => {
                assert!(import.discover);
                assert!(import.path.is_none());
                assert!(import.from.is_none());
                assert!(!import.yes);
            }
            other => panic!("expected an import, not {other:?}"),
        }
        let options = parse(&["mcp", "import", "--from", "codex:user", "--yes"]).unwrap();
        match options.action {
            Action::McpImport(import) => {
                assert!(!import.discover);
                assert!(import.path.is_none());
                assert_eq!(import.from.as_deref(), Some("codex:user"));
                assert!(import.yes);
            }
            other => panic!("expected an import, not {other:?}"),
        }
        for arguments in [
            vec!["mcp", "import"],
            vec!["mcp", "import", "document.json", "--from", "codex:user"],
            vec!["mcp", "import", "document.json", "--discover"],
            vec!["mcp", "import", "--from", "codex:user", "--discover"],
            vec!["mcp", "import", "--discover", "--yes"],
            vec!["mcp", "import", "--discover", "--only", "docs"],
            vec!["mcp", "import", "--discover", "--source", "user"],
        ] {
            assert!(parse(&arguments).is_err(), "{arguments:?}");
        }
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;

    #[test]
    fn a_tui_invocation_takes_a_first_prompt_and_images_only_with_it() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let parse = |arguments: &[&str]| {
            let args = ["--home", directory, "--cwd", directory]
                .into_iter()
                .chain(arguments.iter().copied())
                .map(str::to_owned);
            Options::parse(args)
        };
        let options = parse(&["tui", "-p", "hello"]).unwrap();
        assert!(matches!(options.action, Action::Tui));
        assert_eq!(options.prompt.as_deref(), Some("hello"));
        let options = parse(&["tui", "--resume", "session", "-p", "hello"]).unwrap();
        assert_eq!(options.resume.as_deref(), Some("session"));
        assert_eq!(options.prompt.as_deref(), Some("hello"));
        let options = parse(&["tui", "-p", "hello", "--image", "one.png"]).unwrap();
        assert_eq!(options.images, [PathBuf::from("one.png")]);
        assert!(parse(&["tui", "--image", "one.png"]).is_err());
        assert!(parse(&["tui", "-p", "hello", "--json"]).is_err());
        let options = parse(&["-p", "hello"]).unwrap();
        assert!(matches!(options.action, Action::Chat));
        assert_eq!(options.prompt.as_deref(), Some("hello"));
        let options = parse(&["exec", "-p", "hello"]).unwrap();
        assert!(matches!(options.action, Action::Exec));
        assert_eq!(options.prompt.as_deref(), Some("hello"));
    }
}

#[cfg(test)]
mod worktree_tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Options> {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().canonicalize().unwrap();
        let directory = directory.to_str().unwrap();
        let args = ["--home", directory, "--cwd", directory]
            .into_iter()
            .chain(arguments.iter().copied())
            .map(str::to_owned);
        Options::parse(args)
    }

    fn command(arguments: &[&str]) -> crate::commands::worktree::Command {
        match parse(arguments).unwrap().action {
            Action::Worktree(command) => command,
            other => panic!("expected a worktree command, not {other:?}"),
        }
    }

    #[test]
    fn the_worktree_commands_parse_to_their_own_fields() {
        assert!(matches!(
            command(&["worktree", "list"]),
            crate::commands::worktree::Command::List
        ));
        match command(&["worktree", "remove", "4f2abc"]) {
            crate::commands::worktree::Command::Remove { task_id, force } => {
                assert_eq!(task_id, "4f2abc");
                assert!(!force);
            }
            other => panic!("expected a removal, not {other:?}"),
        }
        match command(&["worktree", "remove", "4f2abc", "--force"]) {
            crate::commands::worktree::Command::Remove { force, .. } => assert!(force),
            other => panic!("expected a removal, not {other:?}"),
        }
        match command(&[
            "worktree",
            "prune",
            "--older-than",
            "12h",
            "--yes",
            "--force",
        ]) {
            crate::commands::worktree::Command::Prune {
                older_than,
                keep,
                yes,
                force,
            } => {
                assert_eq!(older_than.as_deref(), Some("12h"));
                assert_eq!(keep, None);
                assert!(yes);
                assert!(force);
            }
            other => panic!("expected a prune, not {other:?}"),
        }
        match command(&["worktree", "prune", "--keep", "3"]) {
            crate::commands::worktree::Command::Prune {
                older_than, keep, ..
            } => {
                assert_eq!(older_than, None);
                assert_eq!(keep, Some(3));
            }
            other => panic!("expected a prune, not {other:?}"),
        }
        assert_eq!(
            parse(&["worktree", "prune", "--older-than", "soon"])
                .err()
                .unwrap()
                .to_string(),
            "--older-than takes a number and a unit d, h or m, such as 30d"
        );
        for arguments in [vec!["worktree"], vec!["worktree", "show"]] {
            assert_eq!(
                parse(&arguments).err().unwrap().to_string(),
                crate::commands::worktree::USAGE,
                "{arguments:?}"
            );
        }
        assert_eq!(
            parse(&["session", "cleanup", "--keep", "1", "--force"])
                .err()
                .unwrap()
                .to_string(),
            "--force requires worktree remove or worktree prune"
        );
        assert_eq!(
            parse(&["worktree", "list", "--yes"])
                .err()
                .unwrap()
                .to_string(),
            "--yes requires session cleanup, worktree prune or mcp import"
        );
    }

    #[test]
    fn prune_takes_exactly_one_selector() {
        for arguments in [
            vec!["worktree", "prune"],
            vec!["worktree", "prune", "--older-than", "30d", "--keep", "2"],
        ] {
            assert_eq!(
                parse(&arguments).err().unwrap().to_string(),
                crate::commands::worktree::SELECTOR_USAGE,
                "{arguments:?}"
            );
        }
        assert_eq!(
            parse(&[
                "worktree",
                "prune",
                "--older-than",
                "30d",
                "--older-than",
                "12h"
            ])
            .err()
            .unwrap()
            .to_string(),
            "Supply --older-than only once"
        );
        assert!(parse(&["worktree", "prune", "--older-than", "30d"]).is_ok());
        assert!(parse(&["worktree", "prune", "--keep", "0"]).is_ok());
    }

    #[test]
    fn json_belongs_to_the_worktree_commands() {
        assert!(parse(&["worktree", "list", "--json"]).unwrap().json);
        assert!(
            parse(&["worktree", "remove", "4f2abc", "--json"])
                .unwrap()
                .json
        );
        assert_eq!(
            parse(&["skills", "list", "--json"])
                .err()
                .unwrap()
                .to_string(),
            "--json requires exec, migration, a modality command or a worktree command"
        );
    }

    #[test]
    fn creation_flags_ask_for_a_managed_worktree() {
        let options = parse(&["tui", "--worktree"]).unwrap();
        assert!(options.worktree);
        assert_eq!(options.creation_worktree(), Some(serde_json::json!({})));
        let options = parse(&["--worktree"]).unwrap();
        assert_eq!(options.creation_worktree(), Some(serde_json::json!({})));
        let options = parse(&[
            "exec",
            "-p",
            "hello",
            "--worktree",
            "--worktree-base",
            "main",
            "--worktree-branch",
            "dim/fix",
        ])
        .unwrap();
        assert_eq!(
            options.creation_worktree(),
            Some(serde_json::json!({"base": "main", "branch": "dim/fix"}))
        );
        assert_eq!(
            parse(&["exec", "-p", "hello"]).unwrap().creation_worktree(),
            None
        );
        assert_eq!(
            parse(&["--worktree-base", "main"])
                .err()
                .unwrap()
                .to_string(),
            "--worktree-base and --worktree-branch require --worktree"
        );
        assert_eq!(
            parse(&["tui", "--worktree", "--resume", "session"])
                .err()
                .unwrap()
                .to_string(),
            "--worktree creates a new Session and cannot be combined with --resume"
        );
        assert_eq!(
            parse(&["skills", "list", "--worktree"])
                .err()
                .unwrap()
                .to_string(),
            "Commands cannot be combined with chat options"
        );
        assert_eq!(
            parse(&[
                "tui",
                "--worktree",
                "--worktree-base",
                "a",
                "--worktree-base",
                "b"
            ])
            .err()
            .unwrap()
            .to_string(),
            "Supply --worktree-base only once"
        );
    }

    #[test]
    fn env_subcommands_and_repeatable_env_flag() {
        let options = parse(&["tui", "--env", "local", "--env", "gpu-box"]).unwrap();
        assert_eq!(options.envs, vec!["local", "gpu-box"]);

        let options = parse(&["exec", "-p", "hi", "--env", "e2b"]).unwrap();
        assert_eq!(options.envs, vec!["e2b"]);

        assert_eq!(
            parse(&["tui", "--env", "e2b", "--resume", "s1"])
                .err()
                .unwrap()
                .to_string(),
            "--env creates a new Session and cannot be combined with --resume"
        );
        assert_eq!(
            parse(&["skills", "list", "--env", "e2b"])
                .err()
                .unwrap()
                .to_string(),
            "Commands cannot be combined with chat options"
        );

        let list = parse(&["env", "list", "--json"]).unwrap();
        assert!(list.json);
        assert!(matches!(
            list.action,
            Action::Env(crate::commands::env::Command::List)
        ));

        let connect = parse(&[
            "env",
            "connect",
            "sandbox-1",
            "--template",
            "base",
            "--timeout",
            "120",
            "--remote-root",
            "/workspace",
            "--json",
        ])
        .unwrap();
        assert!(connect.json);
        assert!(matches!(
            connect.action,
            Action::Env(crate::commands::env::Command::Connect {
                ref name,
                ref template,
                timeout_seconds,
                ref remote_root,
                ..
            }) if name == "sandbox-1"
                && template.as_deref() == Some("base")
                && timeout_seconds == Some(120)
                && remote_root.as_deref() == Some("/workspace")
        ));

        let disconnect = parse(&["env", "disconnect", "sandbox-1"]).unwrap();
        assert!(matches!(
            disconnect.action,
            Action::Env(crate::commands::env::Command::Disconnect { ref name }) if name == "sandbox-1"
        ));

        let link_list = parse(&["env", "link", "list", "--json"]).unwrap();
        assert!(link_list.json);
        assert!(matches!(
            link_list.action,
            Action::Env(crate::commands::env::Command::Link(
                crate::commands::env::LinkCommand::List
            ))
        ));

        let link_install = parse(&[
            "env",
            "link",
            "install",
            "websocket",
            "--force",
            "--release-url",
            "https://mirror.example/ws",
            "--json",
        ])
        .unwrap();
        assert!(link_install.json);
        assert!(matches!(
            link_install.action,
            Action::Env(crate::commands::env::Command::Link(
                crate::commands::env::LinkCommand::Install {
                    ref plugin,
                    ref release_url,
                    force,
                }
            )) if plugin == "websocket"
                && release_url.as_deref() == Some("https://mirror.example/ws")
                && force
        ));

        let link_add = parse(&[
            "env",
            "link",
            "add",
            "vps-1",
            "websocket-dial",
            "--address",
            "wss://vps.example:7443/rutis",
            "--token-file",
            "/etc/dim/link.token",
            "--ca",
            "/etc/dim/ca.pem",
            "--no-install",
            "--disabled",
        ])
        .unwrap();
        assert!(matches!(
            link_add.action,
            Action::Env(crate::commands::env::Command::Link(
                crate::commands::env::LinkCommand::Add {
                    ref id,
                    ref plugin,
                    ref address,
                    ref token_file,
                    ref ca,
                    enabled: false,
                    auto_install: false,
                    ..
                }
            )) if id == "vps-1"
                && plugin == "websocket-dial"
                && address.as_deref() == Some("wss://vps.example:7443/rutis")
                && token_file.as_deref() == Some("/etc/dim/link.token")
                && ca.as_deref() == Some("/etc/dim/ca.pem")
        ));

        let link_remove = parse(&["env", "link", "remove", "vps-1", "--json"]).unwrap();
        assert!(link_remove.json);
        assert!(matches!(
            link_remove.action,
            Action::Env(crate::commands::env::Command::Link(
                crate::commands::env::LinkCommand::Remove { ref id }
            )) if id == "vps-1"
        ));

        let expose_on = parse(&["env", "expose", "on", "mac-studio", "--json"]).unwrap();
        assert!(expose_on.json);
        assert!(matches!(
            expose_on.action,
            Action::Env(crate::commands::env::Command::Expose(
                crate::commands::env::ExposeCommand::Set {
                    enabled: true,
                    ref target,
                }
            )) if target.as_deref() == Some("mac-studio")
        ));

        let expose_off = parse(&["env", "expose", "off"]).unwrap();
        assert!(matches!(
            expose_off.action,
            Action::Env(crate::commands::env::Command::Expose(
                crate::commands::env::ExposeCommand::Set {
                    enabled: false,
                    target: None,
                }
            ))
        ));

        let share_list = parse(&["env", "share", "list", "--json"]).unwrap();
        assert!(share_list.json);
        assert!(matches!(
            share_list.action,
            Action::Env(crate::commands::env::Command::Share(
                crate::commands::env::ShareCommand::List
            ))
        ));

        let share_connect = parse(&[
            "env",
            "share",
            "connect",
            "rcp://comp-1",
            "--name",
            "studio",
            "--identity",
            "pin-abc",
        ])
        .unwrap();
        assert!(matches!(
            share_connect.action,
            Action::Env(crate::commands::env::Command::Share(
                crate::commands::env::ShareCommand::Connect {
                    ref address,
                    ref target,
                    ref identity,
                }
            )) if address == "rcp://comp-1"
                && target.as_deref() == Some("studio")
                && identity.as_deref() == Some("pin-abc")
        ));

        let share_disconnect = parse(&["env", "share", "disconnect", "studio"]).unwrap();
        assert!(matches!(
            share_disconnect.action,
            Action::Env(crate::commands::env::Command::Share(
                crate::commands::env::ShareCommand::Disconnect { ref target }
            )) if target == "studio"
        ));

        assert_eq!(
            crate::commands::env::normalize_link_plugin_name("websocket-dial"),
            "go:link-websocket-dial"
        );
        assert_eq!(
            crate::commands::env::normalize_link_plugin_name("link-ssh-dial"),
            "go:link-ssh-dial"
        );
        assert_eq!(
            crate::commands::env::normalize_link_plugin_name("go:link-tailscale"),
            "go:link-tailscale"
        );
    }

    #[test]
    fn runtime_enable_disable_and_plugin_json_flags_parse() {
        let enabled = parse(&["runtime", "enable", "node"]).unwrap();
        assert!(matches!(
            enabled.action,
            Action::RuntimeConfig {
                ref name,
                source: None,
                auto: Some(true),
            } if name == "node"
        ));

        let disabled = parse(&["runtime", "disable", "python"]).unwrap();
        assert!(matches!(
            disabled.action,
            Action::RuntimeConfig {
                ref name,
                source: None,
                auto: Some(false),
            } if name == "python"
        ));

        let slots_prefix_json = parse(&["--json", "plugin", "slots"]).unwrap();
        assert!(slots_prefix_json.json);
        assert!(matches!(
            slots_prefix_json.action,
            Action::Plugin { ref method, .. } if method == "plugin.slots"
        ));

        let slots_suffix_json = parse(&["plugin", "slots", "--json"]).unwrap();
        assert!(matches!(
            slots_suffix_json.action,
            Action::Plugin { ref method, ref params }
                if method == "plugin.slots" && params["__json"] == true
        ));

        let check_prefix_json = parse(&["--json", "plugin", "check", "./demo"]).unwrap();
        assert!(check_prefix_json.json);
        assert!(matches!(
            check_prefix_json.action,
            Action::Plugin { ref method, .. } if method == "plugin.check"
        ));

        assert!(parse(&["--json", "plugin", "list"]).is_err());
    }

    #[test]
    fn acp_help_parses_to_dedicated_help_without_affecting_top_level_help() {
        let parse_raw = |arguments: &[&str]| {
            Options::parse(arguments.iter().map(|argument| (*argument).to_owned()))
        };
        assert!(matches!(
            parse_raw(&["acp", "--help"]).unwrap().action,
            Action::AcpHelp
        ));
        assert!(matches!(
            parse_raw(&["acp", "-h"]).unwrap().action,
            Action::AcpHelp
        ));
        assert!(matches!(
            parse_raw(&[
                "--home",
                "/tmp/isolated-acp-home",
                "--model-config",
                "/tmp/nonexistent-model.json",
                "acp",
                "--agent",
                "ops",
                "--protocol",
                "auto",
                "--help",
            ])
            .unwrap()
            .action,
            Action::AcpHelp
        ));
        assert!(matches!(
            parse_raw(&["--help"]).unwrap().action,
            Action::Help
        ));
        assert!(
            ACP_HELP.starts_with(
                "Usage: dimcode [--home PATH] [--model-config PATH] acp [--agent ID] [--protocol v1|auto]\n"
            )
        );
        assert!(ACP_HELP.contains("Protocol & framing:"));
        assert!(ACP_HELP.contains("Negotiated version: ACP v1 by default"));
        assert!(ACP_HELP.contains("the client selects v1 or v2 (preview)"));
        assert!(ACP_HELP.contains("\n  --protocol v1|auto "));
        assert!(ACP_HELP.contains("Max single frame size: 16 MiB"));
        assert!(ACP_HELP.contains("frame_too_large"));
        assert!(ACP_HELP.contains("--agent ID"));
        assert!(ACP_HELP.contains("--home PATH"));
        assert!(ACP_HELP.contains("--model-config PATH"));
    }
}
