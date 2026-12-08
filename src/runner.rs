//! Runners (SPEC §10.1): entities whose `dreams.runner/command` holds a
//! program and its arguments, as JSON text. The command is spawned
//! directly, never through a shell, with tokens replaced inside each
//! element. Runner commands are code, so none runs until a person
//! confirms a deploy that shows it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use dialog_artifacts::Entity;
use serde_json::json;
use tokio::io::AsyncWriteExt;

use dialog_query::Query;

use crate::error::{Error, Result};
use crate::text::truncate_bytes;
use crate::vault::Vault;

pub const COMMAND: &str = "dreams.runner/command";
pub const TIMEOUT: &str = "dreams.runner/timeout";
/// The folder an agent runs in when its task names none.
pub const DEFAULT_CWD: &str = "workspace";
const MAX_STDERR_BYTES: usize = 4 * 1024;

pub use crate::concepts::Runner;
pub use crate::concepts::runner::DEFAULT_TIMEOUT;

/// Every runner in the vault: every member of the Runner concept.
pub async fn all(vault: &Vault) -> Result<Vec<Runner>> {
    vault.members(Query::<Runner>::default()).await
}

/// The runner `entity`, when it is one.
pub async fn of(vault: &Vault, entity: &Entity) -> Result<Option<Runner>> {
    Ok(vault.members(Query::<Runner> { this: entity.clone().into(), ..Default::default() }).await?.pop())
}

/// The runner at `href`, checked.
pub async fn load(vault: &Vault, href: &str) -> Result<Runner> {
    let entity = crate::entity::resolve(vault, href).await?;
    let r = of(vault, &entity).await?.ok_or_else(|| Error::invalid(format!("{href} is not a runner")))?;
    r.check()?;
    Ok(r)
}

/// `30s`, `15m`, `2h`, `1d`, `1w` to seconds. Zero is an error.
pub fn parse_duration(text: &str) -> Result<u64> {
    let bad = || Error::invalid(format!("bad duration {text:?}: use a number and one of s, m, h, d, w"));
    let (digits, unit) = text.split_at(text.len().saturating_sub(1));
    let n: u64 = digits.parse().map_err(|_| bad())?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return Err(bad()),
    };
    if n == 0 {
        return Err(Error::invalid("duration must be greater than zero"));
    }
    Ok(n * mult)
}

/// The pairs in a dotenv file, read without touching our own environment.
/// For webhooks only: agents never get these.
pub fn env_file(path: &Path) -> Result<Vec<(String, String)>> {
    let bad = |e| Error::invalid(format!("env file {}: {e}", path.display()));
    dotenvy::from_path_iter(path).map_err(bad)?.map(|r| r.map_err(bad)).collect()
}

/// The folder an agent runs in: `cwd`, or `workspace`. A leading `~/` is
/// the home folder; a relative path is relative to the vault folder.
pub fn work_dir(vault: &Path, cwd: Option<&str>) -> PathBuf {
    let cwd = cwd.unwrap_or(DEFAULT_CWD);
    if let (Some(rest), Some(home)) = (cwd.strip_prefix("~/"), std::env::var_os("HOME")) {
        return PathBuf::from(home).join(rest);
    }
    vault.join(cwd)
}

/// What one run makes available to the command, as tokens and as
/// environment variables.
#[derive(Debug, Clone)]
pub struct Context {
    pub vault: PathBuf,
    pub task: String,
    pub run: String,
    /// The session the agent writes as: its writes don't wake its own task.
    pub session: String,
    /// A generated MCP config that points back at this vault as `session`.
    pub mcp: PathBuf,
    /// Where a command may write its last message instead of stdout.
    pub out: PathBuf,
    pub exe: PathBuf,
    /// A folder of the skills the agent gets, one `<name>/SKILL.md` each,
    /// for agents that load skills from files rather than over MCP.
    pub skills: PathBuf,
    /// The names of the skills the agent gets; None for every skill.
    pub skill_names: Option<Vec<String>>,
    /// The daemon's env file, passed to the agent's `serve` for plugin tools.
    pub env_file: Option<PathBuf>,
}

impl Context {
    /// A context with a fresh scratch folder for `{mcp}` and `{out}`.
    pub fn new(
        vault: &Path,
        task: &str,
        run: &str,
        session: &str,
        skill_names: Option<Vec<String>>,
        env_file: Option<PathBuf>,
    ) -> Result<Context> {
        let scratch = std::env::temp_dir().join(format!("dreams-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(scratch.join("skills"))?;
        let ctx = Context {
            vault: vault.to_path_buf(),
            task: task.into(),
            run: run.into(),
            session: session.into(),
            mcp: scratch.join("mcp.json"),
            out: scratch.join("last-message"),
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dreams")),
            skills: scratch.join("skills"),
            skill_names,
            env_file,
        };
        std::fs::write(&ctx.mcp, ctx.mcp_config())?;
        Ok(ctx)
    }

    /// Remove the scratch folder.
    pub fn clean(&self) {
        if let Some(dir) = self.mcp.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Write the agent's skills into `skills`: those it is given, or all.
    pub fn write_skills(&self, all: &[crate::skill::Skill]) -> Result<()> {
        for s in all.iter().filter(|s| self.skill_names.as_ref().is_none_or(|names| names.contains(&s.name.0))) {
            let dir = self.skills.join(&s.name.0);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("SKILL.md"), s.text())?;
        }
        Ok(())
    }

    fn pairs(&self) -> [(&'static str, String); 8] {
        [
            ("vault", self.vault.to_string_lossy().into_owned()),
            ("task", self.task.clone()),
            ("run", self.run.clone()),
            ("session", self.session.clone()),
            ("mcp", self.mcp.to_string_lossy().into_owned()),
            ("out", self.out.to_string_lossy().into_owned()),
            ("exe", self.exe.to_string_lossy().into_owned()),
            ("skills", self.skills.to_string_lossy().into_owned()),
        ]
    }

    /// A command as the argv to spawn, with `{vault}`, `{task}`, `{run}`,
    /// `{session}`, `{mcp}`, `{out}` and `{exe}` replaced inside each element.
    pub fn resolve(&self, command: &[String]) -> Vec<String> {
        let pairs = self.pairs();
        command
            .iter()
            .map(|arg| pairs.iter().fold(arg.clone(), |acc, (name, value)| acc.replace(&format!("{{{name}}}"), value)))
            .collect()
    }

    /// The same values as `DREAMS_*` variables, plus `PATH` with this
    /// binary's folder first so an agent's shell finds `dreams`.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = self
            .pairs()
            .into_iter()
            .filter(|(name, _)| !["exe", "out", "skills"].contains(name))
            .map(|(name, value)| (format!("DREAMS_{}", name.to_ascii_uppercase()), value))
            .collect();
        let mut path = self.exe.parent().map(Path::to_path_buf).unwrap_or_default().to_string_lossy().into_owned();
        if let Ok(existing) = std::env::var("PATH")
            && !existing.is_empty()
        {
            path = format!("{path}:{existing}");
        }
        env.push(("PATH".into(), path));
        env
    }

    pub fn mcp_config(&self) -> String {
        json!({ "mcpServers": { "dreams": crate::mcp::server_entry(
            &self.exe,
            &self.vault,
            Some(&self.session),
            self.skill_names.as_deref().unwrap_or_default(),
            self.env_file.as_deref(),
        ) } })
            .to_string()
    }
}

/// What came back from the command.
#[derive(Debug, Default)]
pub struct Outcome {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub spawn_error: Option<String>,
}

impl Outcome {
    pub fn failed(error: impl Into<String>) -> Outcome {
        Outcome { spawn_error: Some(error.into()), ..Default::default() }
    }

    /// Why the command failed: it did not start, it timed out, or it exited
    /// non-zero (with the tail of its stderr). Empty on success.
    pub fn failures(&self, timeout: Duration) -> Vec<String> {
        let mut errors: Vec<String> = self.spawn_error.iter().cloned().collect();
        if self.timed_out {
            errors.push(format!("timeout after {}s", timeout.as_secs()));
        }
        if !self.timed_out && self.spawn_error.is_none() && self.exit_code != Some(0) {
            let start = self.stderr.len().saturating_sub(MAX_STDERR_BYTES);
            let (tail, _) = truncate_bytes(&self.stderr[start..], MAX_STDERR_BYTES);
            let tail = tail.trim();
            errors.push(match self.exit_code {
                Some(code) if tail.is_empty() => format!("exit code {code}"),
                Some(code) => format!("exit code {code}: {tail}"),
                None if tail.is_empty() => "killed by signal".to_string(),
                None => format!("killed by signal: {tail}"),
            });
        }
        errors
    }
}

/// Spawn the resolved argv with the prompt on stdin. Stdin and stdout are
/// driven together so neither pipe fills. On timeout the child is killed.
pub async fn spawn(argv: &[String], env: &[(String, String)], cwd: &Path, prompt: &str, timeout: Duration) -> Outcome {
    let mut cmd = tokio::process::Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::failed(format!("cannot start {}: {e}", argv[0])),
    };
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let prompt = prompt.as_bytes().to_vec();
    let feed = async move {
        // A command that never reads stdin closes the pipe; that is not an error.
        let _ = stdin.write_all(&prompt).await;
        let _ = stdin.shutdown().await;
    };
    match tokio::time::timeout(timeout, async { tokio::join!(feed, child.wait_with_output()) }).await {
        Ok((_, Ok(output))) => Outcome {
            exit_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
            ..Default::default()
        },
        Ok((_, Err(e))) => Outcome::failed(format!("waiting for {}: {e}", argv[0])),
        Err(_) => Outcome { timed_out: true, ..Default::default() },
    }
}

/// The command's last message: the `{out}` file when the command wrote
/// one, else stdout.
pub fn last_message(out_file: &Path, stdout: &[u8]) -> Vec<u8> {
    match std::fs::read(out_file) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => stdout.to_vec(),
    }
}

/// Run `runner` once, outside the scheduler, with `prompt` on stdin, and
/// return its last message. A command that does not start, times out, or
/// exits non-zero is an error.
pub async fn invoke(runner: &Runner, vault: &Path, name: &str, prompt: &str) -> Result<String> {
    let ctx = Context::new(vault, name, "", name, None, None)?;
    let cwd = work_dir(vault, None);
    std::fs::create_dir_all(&cwd)?;
    let timeout = Duration::from_secs(runner.timeout_secs()?);
    let outcome = spawn(&ctx.resolve(&runner.argv()?), &ctx.env(), &cwd, prompt, timeout).await;
    let message = last_message(&ctx.out, &outcome.stdout);
    ctx.clean();
    let errors = outcome.failures(timeout);
    if !errors.is_empty() {
        return Err(Error::Runner { message: format!("{}: {}", runner.path.0, errors.join("; ")) });
    }
    Ok(String::from_utf8_lossy(&message).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Context {
        Context {
            vault: "/v".into(),
            task: "tasks/t.json".into(),
            run: "runs/tasks/t/1.md".into(),
            session: "did:key:zT".into(),
            mcp: "/tmp/r/mcp.json".into(),
            out: "/tmp/r/out".into(),
            exe: "/bin/dreams".into(),
            skills: "/tmp/r/skills".into(),
            skill_names: None,
            env_file: None,
        }
    }

    #[test]
    fn tokens_are_replaced_per_element() {
        let argv: Vec<String> =
            ["x", "--vault={vault}", "{task}:{run}", "{missing}", "a {out} b"].iter().map(|s| s.to_string()).collect();
        assert_eq!(ctx().resolve(&argv), ["x", "--vault=/v", "tasks/t.json:runs/tasks/t/1.md", "{missing}", "a /tmp/r/out b"]);
    }

    #[test]
    fn env_names_the_vault_and_session_and_prepends_exe_dir() {
        let env = ctx().env();
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap();
        assert_eq!(get("DREAMS_VAULT"), "/v");
        assert_eq!(get("DREAMS_SESSION"), "did:key:zT");
        assert_eq!(get("DREAMS_MCP"), "/tmp/r/mcp.json");
        assert!(get("PATH").starts_with("/bin"));
        let cfg: serde_json::Value = serde_json::from_str(&ctx().mcp_config()).unwrap();
        assert_eq!(cfg["mcpServers"]["dreams"]["args"][3], "did:key:zT");
    }

    #[test]
    fn a_task_with_skills_gets_only_those() {
        let c = Context { skill_names: Some(vec!["a".into()]), ..ctx() };
        assert_eq!(c.resolve(&["--skill".into(), "{skills}".into()]), ["--skill", "/tmp/r/skills"]);
        let cfg: serde_json::Value = serde_json::from_str(&c.mcp_config()).unwrap();
        let args = cfg["mcpServers"]["dreams"]["args"].as_array().unwrap();
        assert_eq!(args[args.len() - 2..], [serde_json::json!("--skill"), serde_json::json!("a")]);
    }

    #[test]
    fn env_files_take_comments_export_and_quotes() {
        let dir = std::env::temp_dir().join(format!("dreams-env-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(".env");
        std::fs::write(&file, "# secrets\n\nA=1\nexport B=\"x=y\"\nC='z'\n").unwrap();
        let pairs = env_file(&file).unwrap();
        assert_eq!(pairs, [("A".into(), "1".into()), ("B".into(), "x=y".into()), ("C".into(), "z".into())]);
        std::fs::write(&file, "not a pair\n").unwrap();
        assert!(env_file(&file).unwrap_err().to_string().contains(".env"));
        assert!(ctx().env().iter().all(|(k, _)| k != "A"), "agents never get the env file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("15m").unwrap(), 900);
        assert_eq!(parse_duration("1w").unwrap(), 604_800);
        for bad in ["0m", "15", "m", "", "1.5h", "-1m"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn work_dir_is_cwd_or_workspace_in_the_vault() {
        assert_eq!(work_dir(Path::new("/v"), None), Path::new("/v/workspace"));
        assert_eq!(work_dir(Path::new("/v"), Some("/abs")), Path::new("/abs"));
    }
}
