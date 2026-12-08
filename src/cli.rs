//! Command line interface (SPEC §13). `run` is in-process so tests can
//! drive it; nothing here exits the process.

use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use dialog_artifacts::{ArtifactSelector, Instruction};
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::daemon;
use crate::describe;
use crate::feed;
use crate::resolve::{self, Reply};
use crate::runner;
use crate::task;
use crate::error::Error;
use crate::import::{self, FileResult, Options};
use crate::mcp;
use crate::notation;
use crate::opml;
use crate::concept;
use crate::entity;
use crate::note;
use crate::peer;
use crate::plugin;
use crate::search::Search;
use crate::seed;
use crate::value::to_json;
use crate::vault::{self, Vault};

/// dreams: a memory substrate for agents, on DialogDB.
#[derive(Parser)]
#[command(name = "dreams", version, about)]
pub struct Cli {
    /// The vault folder. Default: ~/.dreams
    #[arg(long, global = true, env = "DREAMS_VAULT")]
    vault: Option<PathBuf>,
    /// Print JSON (the same structures the MCP tools return) instead of human output.
    #[arg(long, global = true)]
    json: bool,
    /// Write as a session of this name. A task's agent runs with its own, so
    /// that its writes can be told apart and do not wake it.
    #[arg(long, global = true, env = "DREAMS_SESSION", default_value = "dreams")]
    session: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create the vault if needed and seed the built-in runners, skills, prompts and tasks.
    Init,
    /// Seed the built-in notes again: write every fact that differs from the default.
    RestoreDefaults,
    /// Serve MCP (2026-07-28, stateless) over stdio.
    Serve {
        /// Offer only this skill, by name (repeat for more). Default: every skill.
        #[arg(long)]
        skill: Vec<String>,
        /// Plugin tools read their secrets from this env file. An agent that can read files can read it too.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// Print how a host starts `serve` on this vault, as one `mcpServers` entry.
    /// For example: claude mcp add-json dreams "$(dreams mcp-json)"
    McpJson {
        /// Pass this env file to `serve`, for plugin tools' secrets.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// Notes: entities with a path.
    #[command(subcommand)]
    Note(NoteCmd),
    /// Run a query in Dialog's formal notation (JSON or YAML) from a file, or `-` for stdin.
    Query {
        file: PathBuf,
        #[arg(long, default_value_t = notation::DEFAULT_LIMIT)]
        limit: usize,
    },
    /// The attributes, concepts and rules in the vault.
    Describe { domain: Option<String> },
    /// Installed deductive rules.
    #[command(subcommand)]
    Rule(RuleCmd),
    /// Concepts: named kinds of things.
    #[command(subcommand)]
    Concept(ConceptCmd),
    /// Import .md, .json and .yaml files under a folder (or one file). A file's relative path is its note's path.
    Import {
        path: PathBuf,
        /// Domain for keys of untyped documents.
        #[arg(long, default_value = import::DEFAULT_DOMAIN)]
        domain: String,
    },
    /// Content packs: folders of runners, skills, prompts, tasks, webhooks,
    /// concepts and rules, with a manifest.yaml, installed under packs/<name>/.
    #[command(subcommand)]
    Pack(PackCmd),
    /// Write every note to a folder, at its path, as a document of the
    /// concept it was last written through (or note).
    Export {
        dir: PathBuf,
        /// Only this concept's instances, as that concept.
        #[arg(long)]
        concept: Option<String>,
    },
    /// Rebuild the search index.
    Reindex,
    /// Notes updated at or after a time (Unix ms).
    Changes {
        #[arg(long, default_value_t = 0)]
        since: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Report husks, path collisions and set-aside rules.
    Doctor,
    /// Scheduled tasks.
    #[command(subcommand)]
    Task(TaskCmd),
    /// Runners: the commands that start agents.
    #[command(subcommand)]
    Runner(RunnerCmd),
    /// Plugins: sandboxed Luau code in the vault, beside a plugin.yaml.
    #[command(subcommand)]
    Plugin(PluginCmd),
    /// Turn any URL into a feed: preview it, or --subscribe to save it. Also `feed list` and `feed pull`.
    Feed(FeedArgs),
    /// Fire every due task once, then exit.
    Tick {
        /// An env file (KEY=value lines) webhooks' `$VARS` come from. Agents never see it.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// Folders this vault syncs with.
    #[command(subcommand)]
    Remote(RemoteCmd),
    /// Pull every remote's changes.
    Pull,
    /// Pull, then push to every remote of the vault and of `public`.
    Sync,
    /// This device, and the devices that may sync this vault.
    #[command(subcommand)]
    Device(DeviceCmd),
    /// Other people's vaults you follow, by petname.
    #[command(subcommand)]
    Peer(PeerCmd),
    /// Copy a note into your public repository and push it.
    Publish { note: String },
    /// Run the scheduler: tick every --interval, and when the vault changes.
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCmd>,
        #[arg(long, default_value = "1m")]
        interval: String,
        #[arg(long, default_value = "2s")]
        poll: String,
        /// An env file (KEY=value lines) webhooks' `$VARS` come from. Agents never see it.
        #[arg(long)]
        env: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum TaskCmd {
    /// Write a task. It runs only after `task deploy`.
    Add {
        path: String,
        /// A runner, a webhook, or a plugin (its folder or its plugin.yaml).
        #[arg(long)]
        runner: String,
        #[arg(long)]
        every: String,
        /// The prompt, or `-` to read it from stdin. A webhook reads none.
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        /// Fire only when this query's rows change: a file in formal notation.
        #[arg(long)]
        when: Option<PathBuf>,
        /// Fire when a note with this tag changes.
        #[arg(long)]
        tag: Option<String>,
        /// Fire when a note whose path matches this pattern changes.
        #[arg(long)]
        glob: Option<String>,
        /// Fire when a note of this concept changes.
        #[arg(long = "type")]
        concept: Option<String>,
        /// Give the agent only this skill, by name (repeat for more). Default: every skill.
        #[arg(long)]
        skill: Vec<String>,
        /// A plugin task's entry: `main` (the default) or a tool's name.
        #[arg(long)]
        entry: Option<String>,
        /// A plugin task's input, as JSON: `{name}` in its strings is filled from each new row.
        #[arg(long)]
        input: Option<String>,
    },
    /// Every task and its state on this device.
    List,
    /// Run a task (or every task) as it is now on this device, after you confirm.
    /// Needs a person at a terminal: an agent can't deploy.
    Deploy { task: Option<String> },
    /// Stop running a task on this device.
    Disable { task: String },
    /// Delete a task note. Its receipts stay.
    Rm { task: String },
    /// Evaluate one task now: whether it is due, and the rows that changed.
    Check { task: String },
    /// Fire a task on the next tick; with --now, here and now, deployed or not.
    Run {
        task: String,
        #[arg(long)]
        now: bool,
        /// An env file (KEY=value lines) webhooks' `$VARS` come from. Agents never see it.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// A task's receipts, newest first.
    Runs { task: String },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Every plugin: its path, name, status on this device, and tools.
    List,
    /// Run every check a deploy runs: prints ok, or the first error.
    Check { plugin: String },
    /// Show a plugin's grants and code, and run it here after you confirm.
    /// Needs a person at a terminal: an agent can't deploy.
    Deploy {
        plugin: String,
        /// The env file its secrets come from: the deploy lists any it doesn't set.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// Stop running a plugin on this device.
    Disable { plugin: String },
    /// Invoke a deployed plugin, or dry-run one that isn't.
    Invoke {
        plugin: String,
        /// `main`, or a tool's name.
        #[arg(long, default_value = "main")]
        entry: String,
        /// The input, as JSON, or `-` to read it from stdin. Default: {}.
        #[arg(long)]
        input: Option<String>,
        /// Make no writes and send nothing but GET and HEAD; list what it would do.
        /// A plugin that isn't deployed gets no network at all.
        #[arg(long)]
        dry_run: bool,
        /// The env file its secrets come from.
        #[arg(long)]
        env: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum RunnerCmd {
    /// Write a runner: dreams runner add runners/x.json -- program args...
    Add {
        path: String,
        #[arg(long)]
        timeout: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Every runner.
    List,
}

/// Print a URL as a feed: its own feed, the feed it links to, or one built
/// from its links and sitemap. Nothing is written without --subscribe.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
struct FeedArgs {
    #[command(subcommand)]
    cmd: Option<FeedCmd>,
    url: Option<String>,
    #[command(flatten)]
    scrape: feed::Scrape,
    /// Save the feed and its items. tasks/pull-feeds.json pulls it twice a day once deployed.
    #[arg(long)]
    subscribe: bool,
    /// The feed note's path. Default: feeds/<url-slug>.md.
    #[arg(long, requires = "subscribe")]
    path: Option<String>,
    /// The feed note's title. Default: the feed's own.
    #[arg(long, requires = "subscribe")]
    title: Option<String>,
    /// What the agent that processes the items must do with them.
    #[arg(long, requires = "subscribe")]
    instructions: Option<String>,
}

#[derive(Subcommand)]
enum FeedCmd {
    /// Every feed.
    List,
    /// Pull one feed, or every feed, and print the new items.
    Pull { feed: Option<String> },
    /// Add every feed in an OPML file. Writes feed notes only, at feeds/<url-slug>.md, with each `category` and enclosing folder as tags;
    /// tasks/pull-feeds.json pulls their items. Feeds already here are left alone.
    Import { file: PathBuf },
    /// Write every feed as OPML, to FILE or stdout.
    Export { file: Option<PathBuf> },
}

#[derive(Subcommand)]
enum RemoteCmd {
    /// Sync with LOCATION: a folder, ucan+https://<access service>, or s3://<bucket>?endpoint=<url>&region=<r>
    /// (credentials from AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY). An empty
    /// folder becomes this vault's remote; a folder another device set up
    /// needs its `dreams device add` first.
    Add {
        name: String,
        location: String,
        /// A remote of the public repository instead.
        #[arg(long)]
        public: bool,
        /// For an S3 remote another device set up: its repository DID.
        #[arg(long)]
        repository: Option<String>,
        /// A delegation file from that device's `dreams device add`.
        #[arg(long)]
        delegation: Option<PathBuf>,
    },
    List,
    Rm {
        name: String,
        #[arg(long)]
        public: bool,
    },
}

#[derive(Subcommand)]
enum DeviceCmd {
    /// Print this device's DID, for `dreams device add` on another device.
    Id,
    /// Let the device DID sync this vault: leaves a delegation in each remote folder.
    Add { did: String },
    /// Stop the device DID syncing: enforced by UCAN access services only.
    Revoke { did: String },
}

#[derive(Subcommand)]
enum PeerCmd {
    /// Follow the vault published at LOCATION (a folder, or s3:// with
    /// --repository and --delegation) as NAME. Its notes are dreams://NAME/<path>.
    Add {
        name: String,
        location: String,
        #[arg(long)]
        repository: Option<String>,
        #[arg(long)]
        delegation: Option<PathBuf>,
    },
    List,
    Rm { name: String },
    /// Let the device DID follow what you publish.
    Grant { did: String },
    /// Stop the device DID following what you publish: enforced by UCAN access services only.
    Revoke { did: String },
}

#[derive(Subcommand)]
enum DaemonCmd {
    /// Start the daemon at login and keep it running (launchd or systemd).
    Install {
        /// An env file for webhooks' `$VARS`: its path, not its values, goes in the service file.
        #[arg(long)]
        env: Option<PathBuf>,
    },
    /// Stop it and remove it.
    Uninstall,
}

#[derive(Subcommand)]
enum NoteCmd {
    /// Create or update the note at PATH from a document in FILE (or stdin):
    /// Markdown with frontmatter, JSON or YAML, by PATH's extension.
    Put { path: String, file: Option<PathBuf> },
    /// Print a note as a document of the concept it was last written through
    /// (or note), in its path's format (or JSON with --json).
    Get {
        note: String,
        /// Every fact of the entity, by relation.
        #[arg(long)]
        raw: bool,
    },
    /// Delete a note: retract every fact of its entity.
    Rm {
        note: String,
    },
    /// List notes, newest first.
    List {
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Full-text search.
    Search {
        q: String,
        /// Search a followed vault, by petname.
        #[arg(long)]
        peer: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Every value a note's attributes have held, oldest first.
    History {
        note: String,
        #[arg(long)]
        attribute: Option<String>,
    },
    /// Notes whose title, content or path hold several values after a sync.
    Conflicts {
        /// Check these attributes instead.
        #[arg(long)]
        attribute: Vec<String>,
    },
    /// Each conflicting value as a diff from the value before both changes.
    Diff {
        note: String,
        #[arg(long, default_value = note::CONTENT)]
        attribute: String,
    },
    /// Settle a conflict with the value in FILE (`-` for stdin), with
    /// code's line merge when it is clean, or with --auto, a runner's merge.
    Resolve {
        note: String,
        file: Option<PathBuf>,
        #[arg(long, default_value = note::CONTENT)]
        attribute: String,
        #[arg(long)]
        auto: bool,
        #[arg(long, default_value = resolve::DEFAULT_RUNNER)]
        runner: String,
    },
}

#[derive(Subcommand)]
enum ConceptCmd {
    /// Print a concept's definition in formal notation.
    Get { name: String },
    /// Name a concept, from a file in formal notation (JSON or YAML, or `-`).
    Define { name: String, file: PathBuf },
}

#[derive(Subcommand)]
enum PackCmd {
    /// Install a pack folder, or update it: what the pack dropped is removed. Its tasks run after `task deploy`.
    Install {
        dir: PathBuf,
        /// Overwrite pack notes edited here.
        #[arg(long)]
        force: bool,
    },
    /// Installed packs.
    List,
    /// Remove everything a pack installed. Pack notes edited here are kept as yours.
    Uninstall {
        name: String,
        /// Remove pack notes edited here too.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum RuleCmd {
    /// Install a deductive rule from a file in formal notation (or `-`).
    Add { file: PathBuf },
    /// List installed rules.
    List,
    /// Uninstall a rule by its entity.
    Rm { entity: String },
}

/// Stack for the threads that run commands.
pub const STACK: usize = 64 << 20;

/// Asks a person to confirm `text`: true for yes.
pub type Confirm<'a> = &'a mut (dyn FnMut(&str) -> io::Result<bool> + Send);

/// Ask on the controlling terminal, not on stdin, which can hold a task prompt.
/// A process with no terminal (a daemon's agent, most agent shells) fails
/// here: that is what keeps deploys for people.
// ponytail: TIOCSTI can still type into a terminal on old Linux kernels; macOS and Linux 6.2+ block it.
pub fn tty_confirm(text: &str) -> io::Result<bool> {
    let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    write!(tty, "{text} [y/N] ")?;
    tty.flush()?;
    let mut line = String::new();
    io::BufReader::new(&tty).read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// Parse `args` (including argv[0]) and run. Returns the exit code.
pub fn run<I, T>(
    args: I,
    stdin: &mut (dyn Read + Send),
    stdout: &mut (dyn Write + Send),
    stderr: &mut dyn Write,
    confirm: Confirm,
) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let out: &mut dyn Write = if e.use_stderr() { stderr } else { stdout };
            let _ = write!(out, "{}", e.render());
            return e.exit_code();
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(STACK).build() {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(stderr, "error: {e}");
            return 1;
        }
    };
    // Dialog's sync futures are deep: run on a thread with room for them.
    let result = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, || runtime.block_on(execute(cli, stdin, stdout, confirm)))
            .expect("a thread")
            .join()
            .expect("the command thread")
    });
    match result {
        Ok(()) => 0,
        Err(err) => {
            if let Some(io_err) = err.downcast_ref::<io::Error>()
                && io_err.kind() == io::ErrorKind::BrokenPipe
            {
                return 0;
            }
            match err.downcast_ref::<Error>() {
                Some(e) => {
                    let mut v = serde_json::to_value(e).unwrap_or_default();
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("message".into(), json!(e.to_string()));
                    }
                    let _ = writeln!(stderr, "{v}");
                }
                None => {
                    let _ = writeln!(stderr, "error: {err:#}");
                }
            }
            1
        }
    }
}

fn vault_dir(cli: &Cli) -> Result<PathBuf, Error> {
    let dir = match &cli.vault {
        Some(d) => d.clone(),
        None => std::env::home_dir().ok_or_else(|| Error::invalid("no home folder; pass --vault"))?.join(".dreams"),
    };
    std::path::absolute(&dir).map_err(|e| Error::invalid(format!("{}: {e}", dir.display())))
}

/// Open the vault, seeding it when this call creates it.
async fn open(dir: &Path, session: &str) -> Result<Vault, Error> {
    let created = !dir.join("dialog").exists();
    let v = Vault::open_as(dir, session).await?;
    if created {
        seed::seed(&v).await?;
    }
    Ok(v)
}

async fn execute(cli: Cli, stdin: &mut dyn Read, out: &mut dyn Write, confirm: Confirm<'_>) -> anyhow::Result<()> {
    let json = cli.json;
    let dir = vault_dir(&cli)?;
    match cli.command {
        Command::Init => {
            let v = Vault::open_as(&dir, &cli.session).await?;
            let seeded = seed::seed(&v).await?;
            writeln!(out, "initialized {}", dir.display())?;
            report(out, json, seeded)?;
        }
        Command::RestoreDefaults => {
            let v = open(&dir, &cli.session).await?;
            report(out, json, seed::seed(&v).await?)?;
        }
        Command::Serve { skill, env } => {
            install_tracing("warn");
            let v = open(&dir, &cli.session).await?;
            let search = Search::open(&dir)?;
            mcp::serve(v, search, skill, env).await?;
        }
        Command::McpJson { env } => {
            let exe = std::env::current_exe()?;
            let session = (cli.session != "dreams").then_some(cli.session.as_str());
            let env = env.map(std::path::absolute).transpose()?;
            print_json(out, &mcp::server_entry(&exe, &dir, session, &[], env.as_deref()))?;
        }
        Command::Note(cmd) => note_cmd(cmd, &open(&dir, &cli.session).await?, &dir, stdin, out, json).await?,
        Command::Query { file, limit } => {
            let v = open(&dir, &cli.session).await?;
            let text = read_text(&file, stdin)?;
            let rows = notation::query(&v, &Json::String(text), limit).await?;
            print_json(out, &rows)?;
        }
        Command::Describe { domain } => {
            let v = open(&dir, &cli.session).await?;
            print_json(out, &describe::describe(&v, domain.as_deref()).await?)?;
        }
        Command::Rule(cmd) => {
            let v = open(&dir, &cli.session).await?;
            match cmd {
                RuleCmd::Add { file } => {
                    let id = notation::define_rule(&v, &Json::String(read_text(&file, stdin)?)).await?;
                    writeln!(out, "{id}")?;
                }
                RuleCmd::List => print_json(out, &describe::describe(&v, Some("dialog.rule")).await?["rules"])?,
                RuleCmd::Rm { entity } => {
                    let e = crate::value::entity(&entity)?;
                    let claims = v.claims(ArtifactSelector::new().of(e)).await?;
                    if claims.is_empty() {
                        return Err(Error::not_found(entity).into());
                    }
                    v.write(claims.into_iter().map(Instruction::Retract).collect()).await?;
                }
            }
        }
        Command::Concept(cmd) => {
            let v = open(&dir, &cli.session).await?;
            match cmd {
                ConceptCmd::Get { name } => print_json(out, &concept::get(&v, &name).await?)?,
                ConceptCmd::Define { name, file } => {
                    let (e, warnings) = concept::define(&v, &name, &Json::String(read_text(&file, stdin)?)).await?;
                    writeln!(out, "{name}: {e}")?;
                    for w in warnings {
                        eprintln!("warning: {w}");
                    }
                }
            }
        }
        Command::Import { path, domain } => {
            let v = open(&dir, &cli.session).await?;
            let docs = if path.is_dir() {
                import::read_dir(&path)?
            } else {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                vec![(name, std::fs::read_to_string(&path)?)]
            };
            let results = import::import(&v, &docs, &Options { domain, ..Default::default() }).await?;
            report(out, json, results)?;
        }
        Command::Pack(cmd) => match cmd {
            PackCmd::Install { dir: from, force } => {
                let (name, docs) = crate::pack::read(&from)?;
                let v = open(&dir, &crate::pack::session(&name)).await?;
                pack_report(out, json, crate::pack::install(&v, &name, &docs, force).await?)?;
                if !json {
                    writeln!(out, "Its tasks run here after `dreams task deploy`.")?;
                }
            }
            PackCmd::List => print_json(out, &crate::pack::list(&open(&dir, &cli.session).await?).await?)?,
            PackCmd::Uninstall { name, force } => {
                let v = open(&dir, &crate::pack::session(&name)).await?;
                pack_report(out, json, crate::pack::uninstall(&v, &name, force).await?)?;
            }
        },
        Command::Export { dir: to, concept } => {
            let v = open(&dir, &cli.session).await?;
            report(out, json, import::export(&v, &to, concept.as_deref()).await?)?;
        }
        Command::Reindex => {
            let v = open(&dir, &cli.session).await?;
            let n = Search::reset(&dir)?.catch_up(&v).await?;
            writeln!(out, "indexed {}", n.unwrap_or_default())?;
        }
        Command::Changes { since, limit } => {
            let v = open(&dir, &cli.session).await?;
            let rows = mcp::changes(&v, since, limit).await?;
            if json {
                print_json(out, &rows)?;
            } else {
                for r in rows {
                    writeln!(out, "{}  {}", r["updated"], r["path"].as_str().unwrap_or("(no path)"))?;
                }
            }
        }
        Command::Doctor => {
            let v = open(&dir, &cli.session).await?;
            let report = doctor(&v).await?;
            print_json(out, &report)?;
        }
        Command::Task(cmd) => task_cmd(cmd, &open(&dir, &cli.session).await?, stdin, out, json, confirm).await?,
        Command::Runner(cmd) => {
            let v = open(&dir, &cli.session).await?;
            match cmd {
                RunnerCmd::Add { path, timeout, title, command } => {
                    let mut put = concept::Put::at(&path).field("command", json!(serde_json::to_string(&command)?));
                    if let Some(t) = timeout {
                        runner::parse_duration(&t)?;
                        put = put.field("timeout", json!(t));
                    }
                    if let Some(t) = title {
                        put = put.field("title", json!(t));
                    }
                    concept::put(&v, "runner", put, true).await?;
                    writeln!(out, "wrote {path}")?;
                }
                RunnerCmd::List => {
                    let mut runners = Vec::new();
                    for r in runner::all(&v).await? {
                        let protected = entity::load(&v, &r.this).await?.is_protected();
                        runners.push(match r.argv() {
                            Ok(argv) => json!({"path": r.path.0, "command": argv, "timeout": r.timeout(), "protected": protected}),
                            Err(e) => json!({"path": r.path.0, "error": e.to_string()}),
                        });
                    }
                    runners.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
                    print_json(out, &runners)?;
                }
            }
        }
        Command::Plugin(cmd) => plugin_cmd(cmd, &open(&dir, &cli.session).await?, stdin, out, json, confirm).await?,
        Command::Feed(args) => {
            let v = open(&dir, &cli.session).await?;
            match (args.cmd, args.url) {
                (None, None) => return Err(Error::invalid("give a URL, or `feed list`, `pull`, `import` or `export`").into()),
                (None, Some(url)) if args.subscribe => {
                    let s = feed::subscribe(&v, &url, &args.scrape, args.path, args.title, args.instructions).await?;
                    if json {
                        print_json(out, &s)?;
                    } else {
                        writeln!(out, "wrote {} with {} new items", s.feed, s.items.len())?;
                        for w in &s.warnings {
                            writeln!(out, "warning: {w}")?;
                        }
                        if !s.scheduled {
                            writeln!(out, "Not pulled on a schedule: run `dreams task deploy {}`.", feed::PULL_TASK)?;
                        }
                    }
                }
                (None, Some(url)) => print_json(out, &feed::preview(&url, &args.scrape).await?)?,
                (Some(FeedCmd::List), _) => {
                    let feeds: Vec<Json> = feed::feeds(&v, None)
                        .await?
                        .into_iter()
                        .map(|f| json!({"path": f.path(), "url": f.concept.url.0, "title": f.concept.title.map(|t| t.0)}))
                        .collect();
                    print_json(out, &feeds)?;
                }
                (Some(FeedCmd::Pull { feed: only }), _) => print_json(out, &feed::pull(&v, only.as_deref()).await?)?,
                (Some(FeedCmd::Import { file }), _) => {
                    let r = opml::import(&v, &std::fs::read_to_string(&file)?).await?;
                    if json {
                        print_json(out, &r)?;
                    } else {
                        writeln!(out, "added {} feeds, skipped {} (already feeds)", r.added.len(), r.skipped.len())?;
                        if !r.scheduled {
                            writeln!(out, "Not pulled on a schedule: run `dreams task deploy {}`.", feed::PULL_TASK)?;
                        }
                    }
                }
                (Some(FeedCmd::Export { file }), _) => {
                    let xml = opml::export(&v).await?;
                    match file {
                        Some(f) => std::fs::write(f, xml)?,
                        None => write!(out, "{xml}")?,
                    }
                }
            }
        }
        Command::Remote(cmd) => {
            let v = open(&dir, &cli.session).await?;
            let space = |public: bool| if public { peer::PUBLIC } else { "vault" };
            match cmd {
                RemoteCmd::Add { name, location, public, repository, delegation } => {
                    if let Some(file) = delegation {
                        v.accept(&std::fs::read(file)?).await?;
                    }
                    print_json(out, &peer::add_remote(&v, space(public), &name, &location, repository.as_deref()).await?)?
                }
                RemoteCmd::List => print_json(out, &peer::remotes(&v).await?)?,
                RemoteCmd::Rm { name, public } => peer::rm_remote(&v, space(public), &name).await?,
            }
        }
        Command::Pull => print_json(out, &peer::sync(&open(&dir, &cli.session).await?, false).await?)?,
        Command::Sync => print_json(out, &peer::sync(&open(&dir, &cli.session).await?, true).await?)?,
        Command::Device(cmd) => {
            let v = open(&dir, &cli.session).await?;
            match cmd {
                DeviceCmd::Id => writeln!(out, "{}", v.device())?,
                DeviceCmd::Add { did } => {
                    for f in peer::device_add(&v, &did).await? {
                        writeln!(out, "wrote {}", f.display())?;
                    }
                    writeln!(out, "On that device: dreams remote add <name> <folder>")?;
                    writeln!(out, "For an S3 remote, copy the file there and add --repository {} --delegation <file>", v.repository())?;
                }
                DeviceCmd::Revoke { did } => print_json(out, &peer::revoke(&v, "vault", &did).await?)?,
            }
        }
        Command::Peer(cmd) => {
            let v = open(&dir, &cli.session).await?;
            match cmd {
                PeerCmd::Add { name, location, repository, delegation } => {
                    if let Some(file) = delegation {
                        v.accept(&std::fs::read(file)?).await?;
                    }
                    print_json(out, &peer::follow(&v, &name, &location, repository.as_deref()).await?)?
                }
                PeerCmd::List => {
                    let peers: Vec<_> =
                        peer::remotes(&v).await?.into_iter().filter(|r| r.space.starts_with("peer-")).collect();
                    print_json(out, &peers)?;
                }
                PeerCmd::Rm { name } => peer::rm_remote(&v, &format!("peer-{name}"), &name).await?,
                PeerCmd::Revoke { did } => print_json(out, &peer::revoke(&v, peer::PUBLIC, &did).await?)?,
                PeerCmd::Grant { did } => {
                    for f in peer::peer_grant(&v, &did).await? {
                        writeln!(out, "wrote {}", f.display())?;
                    }
                }
            }
        }
        Command::Publish { note: href } => {
            let v = open(&dir, &cli.session).await?;
            print_json(out, &peer::publish(&v, &href).await?)?;
        }
        Command::Tick { env } => {
            let v = open(&dir, &cli.session).await?;
            print_json(out, &task::tick_with(&v, &mut task::Watches::default(), env.as_deref()).await?)?;
        }
        Command::Daemon { action, interval, poll, env } => match action {
            Some(DaemonCmd::Install { env }) => {
                open(&dir, &cli.session).await?;
                let env = env.map(std::path::absolute).transpose()?;
                daemon::install(&dir, &std::env::current_exe()?, env.as_deref(), out)?;
            }
            Some(DaemonCmd::Uninstall) => daemon::uninstall(&dir, out)?,
            None => {
                install_tracing("info");
                let v = open(&dir, &cli.session).await?;
                let secs = |t: &str| runner::parse_duration(t).map(std::time::Duration::from_secs);
                daemon::run(&v, secs(&interval)?, secs(&poll)?, env.as_deref()).await?;
            }
        },
    }
    Ok(())
}

async fn task_cmd(
    cmd: TaskCmd,
    v: &Vault,
    stdin: &mut dyn Read,
    out: &mut dyn Write,
    json: bool,
    confirm: Confirm<'_>,
) -> anyhow::Result<()> {
    match cmd {
        TaskCmd::Add { path, runner, every, prompt, title, cwd, when, tag, glob, concept, skill, entry, input } => {
            runner::parse_duration(&every)?;
            // A plugin is named by its folder as often as by its manifest.
            let runner = match plugin::entity_of(v, &runner).await {
                Ok(e) if plugin::of(v, &e).await.is_ok_and(|p| p.is_some()) => e.to_string(),
                _ => runner,
            };
            let prompt = match prompt.as_deref() {
                Some("-") => Some(read_text(Path::new("-"), stdin)?),
                _ => prompt,
            };
            let when = match when {
                Some(file) => Some(read_text(&file, stdin)?),
                None if tag.is_some() || glob.is_some() || concept.is_some() => {
                    Some(notation::filter_query(tag.as_deref(), glob.as_deref(), concept.as_deref()).to_string())
                }
                None => None,
            };
            let mut put = concept::Put::at(&path).field("runner", json!(runner)).field("every", json!(every));
            if let Some(p) = prompt {
                put = put.field("prompt", json!(p));
            }
            if let Some(w) = when {
                notation::parse(&Json::String(w.clone()))?;
                put = put.field("when", json!(w));
            }
            if let Some(c) = cwd {
                put = put.field("cwd", json!(c));
            }
            if let Some(t) = title {
                put = put.field("title", json!(t));
            }
            if !skill.is_empty() {
                put = put.field("skills", json!(skill));
            }
            if let Some(e) = entry {
                put = put.field("entry", json!(e));
            }
            if let Some(i) = input {
                let i: Json = serde_json::from_str(&i).map_err(|e| Error::invalid(format!("--input must be JSON: {e}")))?;
                put = put.field("input", i);
            }
            concept::put(v, "task", put, true).await?;
            writeln!(out, "wrote {path}; it runs here after `dreams task deploy {path}`")?;
        }
        TaskCmd::List => {
            let list = task::list(v).await?;
            if json {
                print_json(out, &list)?;
            } else {
                let rows: Vec<Vec<String>> = list
                    .tasks
                    .iter()
                    .map(|t| {
                        let every = t.task.as_ref().map(|x| x.every.0.clone()).unwrap_or_default();
                        let status = if t.changed { format!("{} (changed)", t.status) } else { t.status.clone() };
                        vec![t.path.clone(), status, every, t.due.to_string(), t.error.clone().unwrap_or_default()]
                    })
                    .collect();
                table(out, &["TASK", "STATUS", "EVERY", "DUE", "ERROR"], &rows)?;
                if list.scheduler.stale {
                    writeln!(out, "\nNo scheduler has ticked in five minutes: run `dreams daemon install`.")?;
                }
            }
        }
        TaskCmd::Deploy { task: href } => {
            let plan = task::plan(v, href.as_deref()).await?;
            if plan.is_empty() {
                writeln!(out, "nothing to deploy")?;
                return Ok(());
            }
            let text: String = plan.iter().map(task::Deploy::describe).collect::<Vec<_>>().join("\n");
            write!(out, "{text}")?;
            if !confirm("Deploy these tasks on this device?")? {
                writeln!(out, "nothing deployed")?;
                return Ok(());
            }
            for path in task::apply(v, &plan).await? {
                writeln!(out, "deployed {path}")?;
            }
        }
        TaskCmd::Disable { task: href } => {
            task::disable(v, &href).await?;
            writeln!(out, "disabled {href}")?;
        }
        TaskCmd::Rm { task: href } => {
            crate::feed::delete(v, &href, true).await?;
            writeln!(out, "deleted {href}")?;
        }
        TaskCmd::Check { task: href } => {
            let e = entity::resolve(v, &href).await?;
            print_json(out, &task::evaluate(v, &e, vault::now_ms()).await?)?;
        }
        TaskCmd::Run { task: href, now, env } => {
            if now {
                let e = entity::resolve(v, &href).await?;
                let eval = task::evaluate(v, &e, vault::now_ms()).await?;
                print_json(out, &task::fire(v, &eval, vault::now_ms(), true, env.as_deref()).await?)?;
            } else {
                task::request_run(v, &href).await?;
                writeln!(out, "{href} fires on the next tick")?;
            }
        }
        TaskCmd::Runs { task: href } => {
            let runs: Vec<Json> = task::runs(v, &href).await?.iter().map(|n| Json::Object(n.to_json())).collect();
            print_json(out, &runs)?;
        }
    }
    Ok(())
}

async fn plugin_cmd(
    cmd: PluginCmd,
    v: &Vault,
    stdin: &mut dyn Read,
    out: &mut dyn Write,
    json: bool,
    confirm: Confirm<'_>,
) -> anyhow::Result<()> {
    match cmd {
        PluginCmd::List => {
            let mut rows = Vec::new();
            for (path, _, found) in plugin::all(v).await? {
                rows.push(match found {
                    Ok(p) => {
                        let tools: Vec<String> = p.manifest.tools.keys().map(|t| format!("{}_{t}", p.manifest.name)).collect();
                        json!({"path": path, "name": p.manifest.name, "status": plugin::status(v, &p).await?, "tools": tools})
                    }
                    Err(e) => json!({"path": path, "error": e.to_string()}),
                });
            }
            if json {
                print_json(out, &rows)?;
            } else {
                let text = |j: &Json, k: &str| j[k].as_str().unwrap_or_default().to_string();
                let rows: Vec<Vec<String>> = rows
                    .iter()
                    .map(|r| {
                        let tools = r["tools"].as_array().map(|t| t.iter().filter_map(Json::as_str).collect::<Vec<_>>().join(", "));
                        vec![text(r, "path"), text(r, "name"), text(r, "status"), tools.unwrap_or_else(|| text(r, "error"))]
                    })
                    .collect();
                table(out, &["PLUGIN", "NAME", "STATUS", "TOOLS"], &rows)?;
            }
        }
        PluginCmd::Check { plugin: href } => {
            let p = plugin::find(v, &href).await?;
            plugin::check(v, &p).await?;
            writeln!(out, "ok")?;
        }
        PluginCmd::Deploy { plugin: href, env } => {
            let plan = plugin::plan(v, &href, env.as_deref()).await?;
            if plan.is_empty() {
                writeln!(out, "nothing to deploy: {href} is deployed as it is")?;
                return Ok(());
            }
            for p in &plan {
                write!(out, "{}", p.describe())?;
            }
            if !confirm("Deploy this plugin on this device?")? {
                writeln!(out, "nothing deployed")?;
                return Ok(());
            }
            for path in plugin::apply(v, &plan).await? {
                writeln!(out, "deployed {path}")?;
            }
        }
        PluginCmd::Disable { plugin: href } => {
            plugin::disable(v, &href).await?;
            writeln!(out, "disabled {href}")?;
        }
        PluginCmd::Invoke { plugin: href, entry, input, dry_run, env } => {
            let input = match input.as_deref() {
                None => json!({}),
                Some("-") => serde_json::from_str(&read_text(Path::new("-"), stdin)?)?,
                Some(text) => serde_json::from_str(text).map_err(|e| Error::invalid(format!("--input must be JSON: {e}")))?,
            };
            let env = env.as_deref().map(runner::env_file).transpose()?.unwrap_or_default();
            let opts = plugin::Options { env, dry_run, ..Default::default() };
            let o = plugin::invoke(v, &href, &entry, input, plugin::Caller::Cli, opts).await?;
            if dry_run || json {
                print_json(out, &json!({"output": o.output, "error": o.error, "requests": o.requests, "writes": o.writes, "logs": o.logs}))?;
            } else {
                for line in &o.logs {
                    eprintln!("{line}");
                }
                if let Some(output) = &o.output {
                    print_json(out, output)?;
                }
            }
            if let Some(e) = o.error {
                return Err(Error::invalid(e).into());
            }
        }
    }
    Ok(())
}

async fn note_cmd(
    cmd: NoteCmd,
    v: &Vault,
    dir: &Path,
    stdin: &mut dyn Read,
    out: &mut dyn Write,
    json: bool,
) -> anyhow::Result<()> {
    match cmd {
        NoteCmd::Put { path, file } => {
            let text = match &file {
                Some(f) => std::fs::read_to_string(f)?,
                None => {
                    let mut s = String::new();
                    stdin.read_to_string(&mut s)?;
                    s
                }
            };
            let results = import::import(v, &[(path, text)], &Options::default()).await?;
            if let Some(e) = results.iter().find_map(|r| r.error.clone()) {
                return Err(Error::invalid(e).into());
            }
            report(out, json, results)?;
        }
        NoteCmd::Get { note: href, raw } => {
            let n = entity::get(v, &href).await?;
            let doc = match raw {
                true => None,
                false => import::document(v, &n.entity, None).await?,
            };
            match (doc, json) {
                (None, true) => print_json(out, &n.to_json())?,
                (None, false) => write!(out, "{}", n.markdown())?,
                (Some(doc), true) => print_json(out, &doc)?,
                (Some(doc), false) => write!(out, "{}", import::format(n.path().unwrap_or_default(), &doc)?)?,
            }
        }
        NoteCmd::Rm { note: href } => {
            crate::feed::delete(v, &href, true).await?;
            writeln!(out, "deleted {href}")?;
        }
        NoteCmd::List { tag, prefix, limit } => search(v, dir, out, json, "", tag, prefix, limit).await?,
        NoteCmd::Search { q, peer: None, tag, prefix, limit } => search(v, dir, out, json, &q, tag, prefix, limit).await?,
        NoteCmd::Search { q, peer: Some(name), tag, prefix, limit } => {
            let followed = crate::peer::followed(v, &name).await?;
            search(&followed, dir, out, json, &q, tag, prefix, limit).await?
        }
        NoteCmd::History { note: href, attribute } => {
            let e = entity::resolve(v, &href).await?;
            let rows: Vec<Json> = v
                .history(&e, attribute.as_deref())
                .await?
                .into_iter()
                .map(|(the, asserted, is)| json!({"the": the, "asserted": asserted, "is": to_json(&is)}))
                .collect();
            print_json(out, &rows)?;
        }
        NoteCmd::Conflicts { attribute } => {
            let attrs = if attribute.is_empty() {
                resolve::DEFAULT_ATTRIBUTES.iter().map(|a| a.to_string()).collect()
            } else {
                attribute
            };
            print_json(out, &resolve::list(v, &attrs).await?)?;
        }
        NoteCmd::Diff { note: href, attribute } => {
            let c = resolve::read(v, &href, &attribute).await?.ok_or_else(|| Error::invalid(format!("{href} has no conflict on {attribute}")))?;
            for d in resolve::diffs(&c) {
                write!(out, "{d}")?;
            }
        }
        NoteCmd::Resolve { note: href, file, attribute, auto, runner } => {
            let value = if auto {
                resolve::auto(v, &href, &attribute, &runner).await?
            } else {
                let reply = match file {
                    Some(f) => {
                        let text = read_text(&f, stdin)?;
                        let value = if attribute == note::CONTENT { json!(text) } else { serde_json::from_str(&text).unwrap_or(json!(text)) };
                        Reply { value: Some(value), ..Default::default() }
                    }
                    None => Reply::default(),
                };
                resolve::resolve(v, &href, &attribute, &reply, true).await?
            };
            if json { print_json(out, &value)? } else { writeln!(out, "resolved {href} {attribute}")? }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn search(
    v: &Vault,
    dir: &Path,
    out: &mut dyn Write,
    json: bool,
    q: &str,
    tag: Option<String>,
    prefix: Option<String>,
    limit: usize,
) -> anyhow::Result<()> {
    let s = Search::open_space(dir, &v.space)?;
    s.catch_up(v).await?;
    let hits = s.search(q, tag.as_deref(), prefix.as_deref(), limit)?;
    if json {
        print_json(out, &hits)?;
    } else {
        let rows: Vec<Vec<String>> =
            hits.iter().map(|h| vec![h.path.clone(), h.title.clone().unwrap_or_default(), crate::text::truncate(&h.snippet, 80)]).collect();
        table(out, &["PATH", "TITLE", "TEXT"], &rows)?;
    }
    Ok(())
}

/// Husks (facts but no path), paths held by several entities, and rules Dialog set aside.
async fn doctor(v: &Vault) -> Result<Json, Error> {
    let mut paths: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut with_path = std::collections::HashSet::new();
    for a in v.claims(ArtifactSelector::new().the(vault::relation(note::PATH)?)).await? {
        with_path.insert(a.of.clone());
        if let Some(p) = crate::value::text(&a.is) {
            paths.entry(p.to_string()).or_default().push(a.of.to_string());
        }
    }
    let mut husks = std::collections::BTreeSet::new();
    for a in v.claims(ArtifactSelector::new().the_starting_with("dreams.note/")).await? {
        if !with_path.contains(&a.of) {
            husks.insert(a.of.to_string());
        }
    }
    let collisions: Vec<Json> =
        paths.into_iter().filter(|(_, es)| es.len() > 1).map(|(p, es)| json!({"path": p, "entities": es})).collect();
    let quarantined = describe::describe(v, Some("dreams.note/path")).await?["quarantined"].clone();
    Ok(json!({"husks": husks, "path_collisions": collisions, "quarantined_rules": quarantined}))
}

pub fn install_tracing(default: &str) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(false).try_init();
}

fn read_text(file: &Path, stdin: &mut dyn Read) -> Result<String, Error> {
    if file == Path::new("-") {
        let mut s = String::new();
        stdin.read_to_string(&mut s)?;
        Ok(s)
    } else {
        Ok(std::fs::read_to_string(file)?)
    }
}

fn report(out: &mut dyn Write, json: bool, results: Vec<FileResult>) -> io::Result<()> {
    if json {
        return print_json(out, &json!({"results": results, "errors": results.iter().filter(|r| r.error.is_some()).count()}));
    }
    for r in results {
        match &r.error {
            Some(e) => writeln!(out, "error    {}: {e}", r.path)?,
            None => writeln!(out, "ok       {}", r.path)?,
        }
        for s in &r.skipped {
            writeln!(out, "  skipped {s}")?;
        }
    }
    Ok(())
}

fn pack_report(out: &mut dyn Write, json: bool, r: crate::pack::Report) -> io::Result<()> {
    if json {
        return print_json(out, &r);
    }
    for s in &r.skipped {
        writeln!(out, "skipped  {s}")?;
    }
    for p in &r.removed {
        writeln!(out, "removed  {p}")?;
    }
    for k in &r.kept {
        writeln!(out, "kept     {k}")?;
    }
    report(out, false, r.written)
}

fn print_json<T: Serialize>(out: &mut dyn Write, value: &T) -> io::Result<()> {
    writeln!(out, "{}", serde_json::to_string_pretty(value).expect("values serialize"))
}

fn table(out: &mut dyn Write, headers: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let render_row = |cells: &[&str]| -> String {
        let mut line = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            line.extend(std::iter::repeat_n(' ', widths[i] - cell.chars().count()));
        }
        line.trim_end().to_string()
    };
    writeln!(out, "{}", render_row(headers))?;
    for row in rows {
        writeln!(out, "{}", render_row(&row.iter().map(String::as_str).collect::<Vec<_>>()))?;
    }
    Ok(())
}
