//! Connects ShotCraft to the agents on this computer, so that they start `shotcraft mcp`. Every agent keeps a list of
//! such servers. Claude Code and Codex change theirs with a command, because their running sessions write the same
//! files. Only an entry that Codex already has is changed in the file itself, or it would lose the user's settings.
//! Cursor has a link for it and asks the user itself.

use std::ffi::OsString;
use std::fmt;
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use toml_edit::DocumentMut;

use crate::share::{UNPACK, lasting_program, nanos, open_with};
use crate::{Result, config, doc};

/// ShotCraft's name in the lists of the agents.
const NAME: &str = "shotcraft";

/// For a command that changes a list. Claude Code itself waits up to 20 seconds while other sessions write the file.
const CHANGE_LIMIT: Duration = Duration::from_secs(40);

/// For everything the list of agents waits for.
const LOOK_LIMIT: Duration = Duration::from_secs(10);

/// For ending a command that took too long.
const END_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    Cursor,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::ClaudeCode, Agent::Codex, Agent::Cursor];

    pub fn name(self) -> &'static str {
        match self {
            Agent::ClaudeCode => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Cursor => "Cursor",
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether an agent has ShotCraft in its list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    None,
    ThisCopy,
    /// It starts this instead of the running copy.
    Other(String),
    /// It is on the list, but the user has turned it off in the agent.
    Off,
}

/// Why an agent could not be connected, and what the user can do about it.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    #[error("{0} is no longer on this computer. Install it, then try again.")]
    Gone(Agent),
    #[error("{agent} could not start: {source}. Check that it opens in a terminal, then try again.")]
    Start { agent: Agent, source: std::io::Error },
    #[error("{agent} did not answer within {} seconds. Check that it opens in a terminal, then try again.", limit.as_secs())]
    Timeout { agent: Agent, limit: Duration },
    #[error("{agent} reported a problem. Solve it, then try again. It said: {said}")]
    Refused { agent: Agent, said: String },
    #[error("{0} did not save the change. Close it, then try again.")]
    NotSaved(Agent),
    #[error("{agent} no longer has ShotCraft on its list, because the old entry could not be put back. Choose Connect to try again. {why}")]
    NotRestored { agent: Agent, why: String },
    #[error("This entry has settings of its own, and {agent} would delete them. Change the entry yourself in {}.", path.display())]
    OwnSettings { agent: Agent, path: PathBuf },
    #[error("{0} did not open. Open it yourself, then try again.")]
    NotOpened(Agent),
    #[error("{} cannot be read: {reason}. Correct the file, then try again.", path.display())]
    Unreadable { path: PathBuf, reason: String },
    #[error("ShotCraft runs from a temporary folder. Move it to Applications, open it from there, then try again.")]
    TemporaryFolder,
    #[error("Agents cannot start ShotCraft, because its path has a special character: {}. Move it to another folder, then try again.", .0.display())]
    SpecialPath(PathBuf),
}

/// The agents of this user. Finding them and changing their lists starts programs, so none of it belongs on the thread
/// of a window.
pub struct Agents {
    home: PathBuf,
    /// For the output of commands while they run, and the locks of `alone`.
    run_dir: PathBuf,
    /// Folders of programs. An app that was not started from a terminal does not get the ones the user has set up there.
    folders: Vec<PathBuf>,
    /// Knows the user's own folders. `None` where they are in `folders` already.
    shell: Option<PathBuf>,
    /// Those folders, once the shell has been asked.
    shell_folders: OnceLock<Vec<PathBuf>>,
    /// Where Cursor can be. On Linux, it can be in any folder.
    cursor_apps: Vec<PathBuf>,
    /// Where Claude Code and Codex keep their settings, if not in the usual place.
    claude_dir: Option<PathBuf>,
    codex_dir: Option<PathBuf>,
    /// What agents have to start: this program and whether it needs `UNPACK`.
    program: PathBuf,
    unpack: bool,
    limit: Duration,
    /// A scratch run, which must leave the user's own agents alone. Cursor has no other place for its settings.
    scratch: bool,
}

/// What a finished command has printed.
struct Output {
    success: bool,
    out: String,
    err: String,
}

impl Agents {
    /// The agents as they are now. What the user's shell says is asked for once, so a later look needs a new one of these.
    pub fn here() -> Self {
        // Windows gives every app the folders the user has set up, and a terminal has them too. There, an interactive
        // shell would also be stopped, because it runs in the background.
        let ask_shell = if cfg!(windows) { false } else { File::open("/dev/tty").is_err() };
        Self::new(config::home_override(), ask_shell, |name| std::env::var_os(name))
    }

    fn new(scratch: Option<PathBuf>, ask_shell: bool, var: impl Fn(&str) -> Option<OsString>) -> Self {
        let var = |name| var(name).filter(|value| !value.is_empty());
        // The commands run in another folder than this program.
        let absolute = |dir: PathBuf| std::path::absolute(&dir).unwrap_or(dir);
        let scratch = scratch.map(absolute);
        let home = scratch.clone().or_else(dirs::home_dir).unwrap_or_default();
        // A scratch run ignores the variables, which name the user's own settings.
        let dir = |name, folder| match &scratch {
            Some(scratch) => Some(scratch.join(folder)),
            None => var(name).map(PathBuf::from).map(absolute),
        };
        let mut folders: Vec<PathBuf> = var("PATH").iter().flat_map(std::env::split_paths).filter(|folder| folder.is_absolute()).collect();
        folders.extend(usual_folders(&home));
        let default_shell = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" };
        let (program, unpack) = lasting_program().unwrap_or_else(|_| (NAME.into(), false));
        Self {
            run_dir: config::run_dir(),
            folders,
            shell: ask_shell.then(|| var("SHELL").unwrap_or_else(|| default_shell.into()).into()),
            shell_folders: OnceLock::new(),
            cursor_apps: cursor_apps(&home, [var("LOCALAPPDATA"), var("ProgramFiles")]),
            claude_dir: dir("CLAUDE_CONFIG_DIR", ".claude"),
            codex_dir: dir("CODEX_HOME", ".codex"),
            program,
            unpack,
            limit: CHANGE_LIMIT,
            scratch: scratch.is_some(),
            home,
        }
    }

    /// The agents on this computer, and whether they are connected.
    pub fn find(&self) -> Vec<(Agent, Result<Connection>)> {
        let look = |agent| {
            drop(self.alone(agent));
            (agent, self.connection(agent))
        };
        Agent::ALL.into_iter().filter(|&agent| self.has(agent)).map(look).collect()
    }

    pub fn connection(&self, agent: Agent) -> Result<Connection> {
        Ok(self.says(agent, &self.listed(agent)?))
    }

    /// The agent's entry for ShotCraft. `Null` if it has none.
    fn listed(&self, agent: Agent) -> Result<Value> {
        let file = match agent {
            Agent::ClaudeCode => self.claude_list(),
            Agent::Cursor => self.cursor_list(),
            // Its file is TOML. `list` would do as well, but it contacts every server that has a web address.
            Agent::Codex => {
                let found = self.run(agent, ["mcp", "get", NAME, "--json"], LOOK_LIMIT)?;
                if !found.success && found.err.contains("No MCP server named") {
                    return Ok(Value::Null);
                }
                return serde_json::from_str(&checked(agent, found)?.out).map_err(|e| Problem::Refused { agent, said: e.to_string() }.into());
            }
        };
        Ok(read_list(&file)?["mcpServers"][NAME].clone())
    }

    /// What an entry from `listed` means for ShotCraft.
    fn says(&self, agent: Agent, listed: &Value) -> Connection {
        let entry = if agent == Agent::Codex { &listed["transport"] } else { listed };
        if agent == Agent::Codex && listed["enabled"] == false {
            return Connection::Off;
        }
        if entry.is_null() {
            return Connection::None;
        }
        let ours = self.entry().is_ok_and(|ours| ours["command"] == entry["command"] && ours["args"] == entry["args"]);
        let starts = entry["command"].as_str().or(entry["url"].as_str()).unwrap_or_default();
        if ours { Connection::ThisCopy } else { Connection::Other(starts.to_owned()) }
    }

    /// Adds this copy to the agent's list, in place of another one. Returns what the list says then. Cursor asks the
    /// user before it adds something, so its list can still be the same.
    pub fn connect(&self, agent: Agent) -> Result<Connection> {
        let entry = self.entry()?;
        if !self.has(agent) {
            return Err(Problem::Gone(agent).into());
        }
        let _alone = self.alone(agent);
        let old = self.listed(agent)?;
        match (agent, self.says(agent, &old)) {
            (_, Connection::ThisCopy) => Ok(Connection::ThisCopy),
            (Agent::Cursor, Connection::None) => {
                self.open_link(&cursor_link(&entry))?;
                self.connection(agent)
            }
            (Agent::Cursor, _) => {
                change_list(&self.cursor_list(), |servers| put(servers, &entry))?;
                self.saved(agent, Connection::ThisCopy)
            }
            (_, Connection::None) => self.add(agent, &entry),
            (Agent::Codex, _) => self.replace_in_codex(&entry),
            (Agent::ClaudeCode, _) if has_more(&old) => Err(Problem::OwnSettings { agent, path: self.claude_list() }.into()),
            (Agent::ClaudeCode, _) => self.replace_in_claude_code(&old, &entry),
        }
    }

    /// Takes ShotCraft off the agent's list, whichever copy is on it.
    pub fn disconnect(&self, agent: Agent) -> Result<Connection> {
        let _alone = self.alone(agent);
        if self.connection(agent)? == Connection::None { Ok(Connection::None) } else { self.remove(agent) }
    }

    fn add(&self, agent: Agent, entry: &Value) -> Result<Connection> {
        let add: &[&str] = if agent == Agent::ClaudeCode { &["mcp", "add", "--scope", "user", NAME, "--"] } else { &["mcp", "add", NAME, "--"] };
        let command = std::iter::once(&entry["command"]).chain(entry["args"].as_array().into_iter().flatten()).filter_map(Value::as_str);
        checked(agent, self.run(agent, add.iter().copied().chain(command), self.limit)?)?;
        self.saved(agent, Connection::ThisCopy)
    }

    fn remove(&self, agent: Agent) -> Result<Connection> {
        match agent {
            Agent::ClaudeCode => drop(checked(agent, self.run(agent, ["mcp", "remove", "--scope", "user", NAME], self.limit)?)?),
            Agent::Codex => drop(checked(agent, self.run(agent, ["mcp", "remove", NAME], self.limit)?)?),
            // It has no command or link for this.
            Agent::Cursor => change_list(&self.cursor_list(), |servers| drop(servers.shift_remove(NAME)))?,
        }
        self.saved(agent, Connection::None)
    }

    /// `codex mcp add` would drop everything else the entry has. `codex mcp get` does not even show all of it, such as the
    /// tools that may run without asking.
    fn replace_in_codex(&self, entry: &Value) -> Result<Connection> {
        let (agent, path) = (Agent::Codex, self.codex_list());
        let unreadable = |e: std::io::Error| Problem::Unreadable { path: path.clone(), reason: e.to_string() };
        // The file can be a link to one the user keeps elsewhere.
        let file = std::fs::canonicalize(&path).map_err(unreadable)?;
        let old = std::fs::read_to_string(&file).map_err(unreadable)?;
        let Some(new) = put_in_toml(&old, entry) else { return Err(Problem::OwnSettings { agent, path }.into()) };
        doc::write_atomic(&file, new.as_bytes())?;
        let saved = self.saved(agent, Connection::ThisCopy);
        // Codex can have saved something else meanwhile.
        if saved.is_err() && std::fs::read_to_string(&file).is_ok_and(|now| now == new) {
            doc::write_atomic(&file, old.as_bytes())?;
        }
        saved
    }

    /// Claude Code refuses to add a name twice, so the old entry has to go first. It comes back if this one cannot be added.
    fn replace_in_claude_code(&self, old: &Value, entry: &Value) -> Result<Connection> {
        let agent = Agent::ClaudeCode;
        let Err(why) = self.remove(agent).and_then(|_| self.add(agent, entry)) else { return Ok(Connection::ThisCopy) };
        match self.connection(agent) {
            // The command ran out of time, but not before it had saved the change.
            Ok(Connection::ThisCopy) => return Ok(Connection::ThisCopy),
            Ok(Connection::Other(_)) => return Err(why),
            _ => {}
        }
        let restored = || matches!(self.connection(agent), Ok(Connection::Other(_)));
        let restore = ["mcp", "add-json", "--scope", "user", NAME];
        let old_text = old.to_string();
        // What counts is the list, not what the command says. Claude Code before 2.1.327 does not read a pipe.
        let _ = self.run_with(agent, restore.into_iter().chain(["-"]), &old_text, self.limit);
        if !restored() {
            let _ = self.run(agent, restore.into_iter().chain([old_text.as_str()]), self.limit);
        }
        if restored() { Err(why) } else { Err(Problem::NotRestored { agent, why: why.to_string() }.into()) }
    }

    /// Waits until no other window changes this agent's list, and keeps them from it until the file is dropped. A window
    /// that closes meanwhile still completes its change.
    fn alone(&self, agent: Agent) -> Option<File> {
        // Replacing an entry takes up to three commands.
        let end = Instant::now() + 3 * self.limit;
        std::fs::create_dir_all(&self.run_dir).ok()?;
        let file = File::create(self.run_dir.join(format!("{agent}.lock"))).ok()?;
        // Some network homes have no locks. The list can be used all the same.
        while matches!(file.try_lock(), Err(TryLockError::WouldBlock)) {
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(file)
    }

    /// The setup in the form most agents take it, for one that is not on the list.
    pub fn setup(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&json!({"mcpServers": {NAME: self.entry()?}}))?)
    }

    /// Older versions of Claude Code report success even if they could not write the file.
    fn saved(&self, agent: Agent, expected: Connection) -> Result<Connection> {
        let now = self.connection(agent)?;
        if now == expected { Ok(now) } else { Err(Problem::NotSaved(agent).into()) }
    }

    fn entry(&self) -> Result<Value, Problem> {
        // macOS runs a downloaded app from there until the user has moved it to another folder.
        if self.program.components().any(|part| part.as_os_str() == "AppTranslocation") {
            return Err(Problem::TemporaryFolder);
        }
        let program = self.program.to_str().ok_or_else(|| Problem::SpecialPath(self.program.clone()))?;
        let args: &[&str] = if self.unpack { &[UNPACK, "mcp"] } else { &["mcp"] };
        Ok(json!({"command": program, "args": args}))
    }

    fn claude_list(&self) -> PathBuf {
        self.claude_dir.as_ref().unwrap_or(&self.home).join(".claude.json")
    }

    fn codex_list(&self) -> PathBuf {
        self.codex_dir.clone().unwrap_or_else(|| self.home.join(".codex")).join("config.toml")
    }

    fn cursor_list(&self) -> PathBuf {
        self.home.join(".cursor").join("mcp.json")
    }

    fn has(&self, agent: Agent) -> bool {
        match agent {
            Agent::Cursor => !self.scratch && (self.cursor_apps.iter().any(|app| app.exists()) || self.opens_cursor_links()),
            _ => self.program_of(agent).is_some(),
        }
    }

    /// If there are two copies, the user works with the one that the terminal finds, so the shell's folders come first on
    /// purpose, before those the desktop has given this app. `run_with` starts the copy that this returns.
    fn program_of(&self, agent: Agent) -> Option<PathBuf> {
        let name = if agent == Agent::ClaudeCode { "claude" } else { "codex" };
        find_program(self.shell_folders(), name).or_else(|| find_program(&self.folders, name))
    }

    /// The folders of programs in the user's terminal. Settings of version managers, such as nvm, are often only in
    /// the file for interactive shells.
    fn shell_folders(&self) -> &[PathBuf] {
        const MARK: &str = "shotcraft-path";
        self.shell_folders.get_or_init(|| {
            let Some(shell) = &self.shell else { return Vec::new() };
            let mut ask = Command::new(shell);
            ask.args(["-i", "-l", "-c", &format!("echo {MARK}; printenv PATH")]).current_dir(&self.home);
            let said = finish(&mut ask, "", &self.run_dir, self.limit.min(LOOK_LIMIT)).ok().flatten().map(|said| said.out).unwrap_or_default();
            // The user's own settings can print something too, before and after.
            let path = said.lines().skip_while(|line| *line != MARK).nth(1).unwrap_or_default();
            std::env::split_paths(path).filter(|folder| folder.is_absolute()).collect()
        })
    }

    fn run<'a>(&self, agent: Agent, args: impl IntoIterator<Item = &'a str>, limit: Duration) -> Result<Output, Problem> {
        self.run_with(agent, args, "", limit)
    }

    /// `run` for a command that reads `input`.
    fn run_with<'a>(&self, agent: Agent, args: impl IntoIterator<Item = &'a str>, input: &str, limit: Duration) -> Result<Output, Problem> {
        let program = self.program_of(agent).ok_or(Problem::Gone(agent))?;
        // The user's own folders come first, so that an agent from npm gets the same node as in the terminal.
        let folders = self.shell_folders().iter().map(PathBuf::as_path).chain(program.parent()).chain(self.folders.iter().map(PathBuf::as_path));
        // One that cannot be in a list, because of a colon in its name, must not cost the others.
        let folders = folders.filter(|folder| std::env::join_paths([folder]).is_ok());
        let mut command = Command::new(&program);
        command.args(args).current_dir(&self.home).env("NO_COLOR", "1");
        if let Ok(path) = std::env::join_paths(folders) {
            command.env("PATH", path);
        }
        for (var, dir) in [("CLAUDE_CONFIG_DIR", &self.claude_dir), ("CODEX_HOME", &self.codex_dir)] {
            if let Some(dir) = dir {
                // Codex wants it to exist.
                let _ = std::fs::create_dir_all(dir);
                command.env(var, dir);
            }
        }
        let limit = limit.min(self.limit);
        finish(&mut command, input, &self.run_dir, limit).map_err(|source| Problem::Start { agent, source })?.ok_or(Problem::Timeout { agent, limit })
    }

    /// Whether the desktop knows an app for Cursor's links. Only Linux has the program that tells.
    fn opens_cursor_links(&self) -> bool {
        let Some(program) = find_program(&self.folders, "xdg-mime") else { return false };
        let mut ask = Command::new(program);
        let said = finish(ask.args(["query", "default", "x-scheme-handler/cursor"]), "", &self.run_dir, LOOK_LIMIT);
        said.ok().flatten().is_some_and(|said| !said.out.trim().is_empty())
    }

    fn open_link(&self, link: &str) -> Result<(), Problem> {
        let (program, args): (_, &[&str]) = if cfg!(target_os = "macos") {
            // Its identifier, so that no other app can take the link.
            ("open", &["-b", "com.todesktop.230313mzl4w4u92"])
        } else if cfg!(windows) {
            ("rundll32", &["url.dll,FileProtocolHandler"])
        } else {
            ("xdg-open", &[])
        };
        let program = find_program(&self.folders, program).unwrap_or_else(|| program.into());
        open_with(Command::new(program).args(args).arg(link), &self.run_dir, self.limit.min(LOOK_LIMIT), "").map_err(|_| Problem::NotOpened(Agent::Cursor))
    }
}

/// Where the installers of the agents and of node put programs.
fn usual_folders(home: &Path) -> Vec<PathBuf> {
    let mut folders = vec![home.join(".local").join("bin")];
    if cfg!(windows) {
        folders.extend(dirs::config_dir().map(|dir| dir.join("npm")));
        let local = |dir: PathBuf| [dir.join(r"Microsoft\WinGet\Links"), dir.join(r"Programs\OpenAI\Codex\bin")];
        folders.extend(dirs::data_local_dir().into_iter().flat_map(local));
    } else {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        folders.extend([".claude/local", ".npm-global/bin", ".bun/bin", ".volta/bin"].map(|dir| home.join(dir)));
    }
    if cfg!(target_os = "macos") {
        // The desktop app brings its own Codex, with the same settings.
        folders.push("/Applications/ChatGPT.app/Contents/Resources".into());
    }
    folders
}

fn find_program(folders: &[PathBuf], name: &str) -> Option<PathBuf> {
    let names = if cfg!(windows) { vec![format!("{name}.exe"), format!("{name}.cmd")] } else { vec![name.to_owned()] };
    folders.iter().flat_map(|folder| names.iter().map(|name| folder.join(name))).find(|path| is_program(path))
}

fn is_program(path: &Path) -> bool {
    path.metadata().is_ok_and(|file| {
        #[cfg(unix)]
        let can_run = std::os::unix::fs::PermissionsExt::mode(&file.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let can_run = true;
        file.is_file() && can_run
    })
}

/// Where Cursor is on macOS and Windows. It is called Grok Build since November 2026. On a Mac, new copies have that
/// name and older ones keep theirs. On Windows, the file has kept its name.
fn cursor_apps(home: &Path, [local, programs]: [Option<OsString>; 2]) -> Vec<PathBuf> {
    let folders = ["/Applications".into(), home.join("Applications")];
    let mac = folders.iter().flat_map(|folder| ["Cursor.app", "Grok Build.app"].map(|app| folder.join(app)));
    let windows = [local.map(|dir| PathBuf::from(dir).join("Programs")), programs.map(PathBuf::from)];
    mac.chain(windows.into_iter().flatten().map(|folder| folder.join("cursor").join("Cursor.exe"))).collect()
}

/// See <https://docs.grok.com/build/agents-window/mcp/install-links>.
fn cursor_link(entry: &Value) -> String {
    let config = STANDARD.encode(entry.to_string()).replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
    format!("cursor://anysphere.cursor-deeplink/mcp/install?name={NAME}&config={config}")
}

/// A file with servers under `mcpServers`. An agent that has never had one may not have the file.
fn read_list(path: &Path) -> Result<Value, Problem> {
    let unreadable = |reason: String| Problem::Unreadable { path: path.to_owned(), reason };
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Value::Null),
        Ok(text) => serde_json::from_str(&text).map_err(|e| unreadable(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Err(e) => Err(unreadable(e.to_string())),
    }
}

fn change_list(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
    let mut list = read_list(path)?;
    if let Some(servers) = list["mcpServers"].as_object_mut() {
        change(servers);
    }
    // The file can be a link to one the user keeps elsewhere.
    doc::write_atomic(&std::fs::canonicalize(path)?, format!("{}\n", serde_json::to_string_pretty(&list)?).as_bytes())?;
    Ok(())
}

/// Puts this copy in the place of another one. What the user has added to the entry stays, such as variables.
fn put(servers: &mut Map<String, Value>, entry: &Value) {
    match servers.get_mut(NAME).filter(|old| old["command"].is_string()) {
        Some(old) => ["command", "args"].into_iter().for_each(|key| old[key] = entry[key].clone()),
        None => drop(servers.insert(NAME.into(), entry.clone())),
    }
}

/// `put` for Codex's file, which also turns the entry on. `None` if the entry has no command, but a web address.
fn put_in_toml(toml: &str, entry: &Value) -> Option<String> {
    let mut file: DocumentMut = toml.parse().ok()?;
    let old = file.get_mut("mcp_servers")?.get_mut(NAME)?.as_table_like_mut()?;
    *old.get_mut("command")? = toml_edit::value(entry["command"].as_str()?);
    let args = toml_edit::value(entry["args"].as_array()?.iter().filter_map(Value::as_str).collect::<toml_edit::Array>());
    match old.get_mut("args") {
        Some(old) => *old = args,
        None => drop(old.insert("args", args)),
    }
    if let Some(enabled) = old.get_mut("enabled") {
        *enabled = toml_edit::value(true);
    }
    Some(file.to_string())
}

/// Whether the user has added something to an entry of Claude Code, such as variables.
fn has_more(entry: &Value) -> bool {
    let plain = |(key, value): (&String, &Value)| ["type", "command", "args"].contains(&key.as_str()) || *value == json!({});
    !entry.as_object().is_some_and(|entry| entry.iter().all(plain))
}

/// What the command has printed, or an error with it if it failed.
fn checked(agent: Agent, output: Output) -> Result<Output, Problem> {
    if output.success {
        return Ok(output);
    }
    let said = if output.err.trim().is_empty() { &output.out } else { &output.err };
    let said: String = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = said.chars().take(300).collect();
    Err(Problem::Refused { agent, said: if short.len() < said.len() { short + "…" } else { short } })
}

/// Runs a command to its end. `None` if it takes longer than `limit`, which ends it. Its output goes to files: something
/// it leaves running, such as a helper that the user's shell starts, would hold a pipe open.
fn finish(command: &mut Command, input: &str, dir: &Path, limit: Duration) -> std::io::Result<Option<Output>> {
    std::fs::create_dir_all(dir)?;
    let [out, err] = ["out", "err"].map(|kind| dir.join(format!("agent-{}-{}.{kind}", std::process::id(), nanos())));
    let mut run = || {
        command.stdin(if input.is_empty() { Stdio::null() } else { Stdio::piped() }).stdout(File::create(&out)?).stderr(File::create(&err)?);
        let mut child = on_its_own(command).spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            let input = input.to_owned();
            // On a thread, because a command that does not read would block this one.
            // If it cannot start, the command finds nothing to read and fails.
            let _ = std::thread::Builder::new().spawn(move || stdin.write_all(input.as_bytes()));
        }
        let Some(status) = wait(&mut child, limit)? else {
            end_all(&mut child);
            return Ok(None);
        };
        let text = |path| std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
        Ok(Some(Output { success: status.success(), out: text(&out), err: text(&err) }))
    };
    let result = run();
    for file in [&out, &err] {
        let _ = std::fs::remove_file(file);
    }
    result
}

/// How the program ended, or `None` if it still runs after `limit`.
fn wait(child: &mut Child, limit: Duration) -> std::io::Result<Option<ExitStatus>> {
    let end = Instant::now() + limit;
    while end.checked_duration_since(Instant::now()).is_some() {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.try_wait()
}

/// On Unix, in a process group of its own, so that `end_all` can end it with everything it has started. On Windows,
/// without the terminal window that would open for such a program.
fn on_its_own(command: &mut Command) -> &mut Command {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    }
    command
}

/// Ends a command and what it has started. An agent from npm is only a small program that starts the real one.
fn end_all(child: &mut Child) {
    let id = child.id();
    let (program, args) = if cfg!(windows) {
        ("taskkill", vec!["/T".to_owned(), "/F".to_owned(), "/PID".to_owned(), id.to_string()])
    } else {
        ("kill", vec!["-KILL".to_owned(), "--".to_owned(), format!("-{id}")])
    };
    let killer = on_its_own(Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())).spawn();
    if let Ok(mut killer) = killer {
        let _ = wait(&mut killer, END_LIMIT);
        let _ = killer.kill();
    }
    let _ = child.kill();
    let _ = wait(child, END_LIMIT);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer in a folder of its own, with stand-ins for the agents. Its paths have spaces.
    struct Computer {
        dir: PathBuf,
        agents: Agents,
    }

    impl Drop for Computer {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Writes down its arguments, then does what `add`, `remove` and `get` say: the lines of a script, for Unix and Windows.
    struct StandIn {
        add: [&'static str; 2],
        add_json: [&'static str; 2],
        remove: [&'static str; 2],
        get: [&'static str; 2],
    }

    const FAIL: [&str; 2] = ["echo 'the disk  is full' >&2; exit 3", "echo the disk  is full>&2& exit /b 3"];
    const HANG: [&str; 2] = ["sh -c 'echo $$ > \"$here/pid\"; exec sleep 60'; true", "ping -n 60 127.0.0.1 >nul"];
    const NOTHING: [&str; 2] = ["true", "rem"];

    const CLAUDE: StandIn = StandIn {
        // The entry is the last argument, or comes through the pipe.
        add_json: [
            "[ \"$6\" = - ] && old=$(cat) || old=$6; printf '{\"mcpServers\": {\"shotcraft\": %s}}' \"$old\" > \"$CLAUDE_CONFIG_DIR/.claude.json\"",
            "(echo {\"mcpServers\": {\"shotcraft\": & findstr \"^\" & echo }})>\"%CLAUDE_CONFIG_DIR%\\.claude.json\"",
        ],
        add: ["cp \"$here/new\" \"$CLAUDE_CONFIG_DIR/.claude.json\"", "copy /y \"%here%new\" \"%CLAUDE_CONFIG_DIR%\\.claude.json\" >nul"],
        remove: ["echo '{}' > \"$CLAUDE_CONFIG_DIR/.claude.json\"", "echo {}>\"%CLAUDE_CONFIG_DIR%\\.claude.json\""],
        get: NOTHING,
    };

    const CODEX: StandIn = StandIn {
        add_json: NOTHING,
        add: ["cp \"$here/new\" \"$CODEX_HOME/list\"", "copy /y \"%here%new\" \"%CODEX_HOME%\\list\" >nul"],
        remove: ["rm \"$CODEX_HOME/list\"", "del \"%CODEX_HOME%\\list\""],
        // The new entry, once this copy is in the file.
        get: [
            "grep -qF 'My Apps' \"$CODEX_HOME/config.toml\" 2>/dev/null && exec cat \"$here/new\"
            if [ -f \"$CODEX_HOME/list\" ]; then cat \"$CODEX_HOME/list\"; else echo \"Error: No MCP server named 'shotcraft' found.\" >&2; exit 1; fi",
            "findstr /c:\"My Apps\" \"%CODEX_HOME%\\config.toml\" >nul 2>nul && (type \"%here%new\"& exit /b 0)
            if exist \"%CODEX_HOME%\\list\" (type \"%CODEX_HOME%\\list\") else (echo Error: No MCP server named 'shotcraft' found.>&2& exit /b 1)",
        ],
    };

    impl Computer {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("shotcraft agents {test} {}", std::process::id()));
            for folder in ["bin", "claude", "codex", "home"] {
                std::fs::create_dir_all(dir.join(folder)).unwrap();
            }
            let agents = Agents {
                home: dir.join("home"),
                run_dir: dir.join("run"),
                // The system's own hold what the stand-ins use.
                folders: vec![dir.join("bin"), "/usr/bin".into(), "/bin".into(), r"C:\Windows\System32".into()],
                shell: None,
                shell_folders: OnceLock::new(),
                cursor_apps: vec![dir.join("Cursor.app")],
                claude_dir: Some(dir.join("claude")),
                codex_dir: Some(dir.join("codex")),
                program: dir.join("My Apps").join("shotcraft"),
                unpack: false,
                limit: Duration::from_secs(20),
                scratch: true,
            };
            Self { dir, agents }
        }

        fn install(&self, folder: &str, name: &str, StandIn { add, add_json, remove, get }: StandIn) {
            let folder = self.dir.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            if cfg!(windows) {
                let labels =
                    format!(":add\n{}\nexit /b\n:add-json\n{}\nexit /b\n:remove\n{}\nexit /b\n:get\n{}\nexit /b\n", add[1], add_json[1], remove[1], get[1]);
                let script = format!(
                    "@echo off\nset \"here=%~dp0\"\nset \"what=%~2\"\n:next\nif \"%~1\"==\"\" goto done\n>>\"%here%args\" echo(%~1\nshift\ngoto next\n:done\n>>\"%here%args\" echo(\ngoto %what%\n{labels}"
                );
                return std::fs::write(folder.join(format!("{name}.cmd")), script.replace('\n', "\r\n")).unwrap();
            }
            let case = format!("add) {} ;;\nadd-json) {} ;;\nremove) {} ;;\nget) {} ;;", add[0], add_json[0], remove[0], get[0]);
            let script = format!(
                "#!/bin/sh\n[ $# = 0 ] && exit\nexport here=\"${{0%/*}}\"\nfor arg; do echo \"$arg\"; done >> \"$here/args\"\necho >> \"$here/args\"\ncase \"$2\" in\n{case}\nesac\n"
            );
            executable(&folder.join(name), &script);
            // macOS checks a new program the first time it runs, which can take as long as the limit of a test.
            assert!(Command::new(folder.join(name)).status().unwrap().success());
        }

        /// The commands since the last time, each with its arguments.
        fn commands(&self) -> Vec<Vec<String>> {
            let file = self.dir.join("bin").join("args");
            let text = std::fs::read_to_string(&file).unwrap_or_default().replace('\r', "");
            let _ = std::fs::remove_file(file);
            text.split("\n\n").filter(|command| !command.trim().is_empty()).map(|command| command.trim().lines().map(str::to_owned).collect()).collect()
        }

        /// What the next `add` puts on the list.
        fn next(&self, entry: Value) {
            std::fs::write(self.dir.join("bin").join("new"), entry.to_string()).unwrap();
        }

        fn claude_has(&self, entry: &Value) {
            std::fs::write(self.agents.claude_list(), json!({"mcpServers": {"shotcraft": entry}}).to_string()).unwrap();
        }

        /// Another copy, turned off, with settings that `codex mcp get` does not show.
        fn codex_has_another(&self) -> String {
            let text = r##"developer_instructions = """
[mcp_servers.shotcraft]
command = "an example"
"""

[mcp_servers.shotcraft] # mine
# the one I built
command = "/old/shotcraft"
args = ["mcp"]
enabled = false
enabled_tools = []

[mcp_servers.shotcraft.tools.capture]
approval_mode = "approve"

[mcp_servers.other]
command = "/x"
enabled = false
"##;
            std::fs::write(self.agents.codex_list(), text).unwrap();
            let old = json!({"enabled": false, "transport": {"command": "/old/shotcraft", "args": ["mcp"]}});
            std::fs::write(self.dir.join("codex").join("list"), old.to_string()).unwrap();
            self.next(json!({"enabled": true, "transport": self.ours()}));
            text.to_owned()
        }

        fn ours(&self) -> Value {
            self.agents.entry().unwrap()
        }

        fn path(&self) -> &str {
            self.agents.program.to_str().unwrap()
        }
    }

    #[cfg(unix)]
    fn executable(path: &Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        // Linux does not start a program that is open for writing, and one that another test is just starting would
        // inherit it from here. So another process writes it.
        let text = path.with_extension("txt");
        std::fs::write(&text, script).unwrap();
        std::fs::set_permissions(&text, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Command::new("cp").arg("-p").args([&text, path]).status().unwrap().success());
    }

    #[cfg(not(unix))]
    fn executable(_path: &Path, _script: &str) {}

    fn problem<T: fmt::Debug>(result: Result<T>) -> Problem {
        match result {
            Err(crate::Error::Agent(problem)) => problem,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn claude_code_gets_the_full_path_and_gives_it_back() {
        let computer = Computer::new("claude");
        let agents = &computer.agents;
        assert!(agents.find().is_empty(), "nothing is installed");
        computer.install("bin", "claude", CLAUDE);
        let found = agents.find();
        assert!(matches!(found[..], [(Agent::ClaudeCode, Ok(Connection::None))]), "{found:?}");
        assert!(computer.commands().is_empty(), "the list is only read");

        computer.next(json!({"mcpServers": {"shotcraft": {"type": "stdio", "command": computer.path(), "args": ["mcp"], "env": {}}}}));
        assert_eq!(agents.connect(Agent::ClaudeCode).unwrap(), Connection::ThisCopy);
        assert_eq!(computer.commands(), [["mcp", "add", "--scope", "user", "shotcraft", "--", computer.path(), "mcp"]]);
        assert_eq!(agents.connect(Agent::ClaudeCode).unwrap(), Connection::ThisCopy);
        assert!(computer.commands().is_empty(), "it is connected already");

        assert_eq!(agents.disconnect(Agent::ClaudeCode).unwrap(), Connection::None);
        assert_eq!(computer.commands(), [["mcp", "remove", "--scope", "user", "shotcraft"]]);
        assert_eq!(agents.disconnect(Agent::ClaudeCode).unwrap(), Connection::None);
        assert!(computer.commands().is_empty(), "it is off the list already");
    }

    #[test]
    fn codex_gets_the_full_path_and_gives_it_back() {
        const GET: [&str; 4] = ["mcp", "get", "shotcraft", "--json"];
        let computer = Computer::new("codex");
        let agents = &computer.agents;
        computer.install("bin", "codex", CODEX);
        assert_eq!(agents.connection(Agent::Codex).unwrap(), Connection::None);
        computer.next(json!({"name": "shotcraft", "enabled": true, "transport": computer.ours()}));
        assert_eq!(agents.connect(Agent::Codex).unwrap(), Connection::ThisCopy);
        let add = ["mcp", "add", "shotcraft", "--", computer.path(), "mcp"];
        assert_eq!(computer.commands(), [&GET[..], &GET[..], &add[..], &GET[..]]);
        assert_eq!(agents.disconnect(Agent::Codex).unwrap(), Connection::None);
        assert_eq!(computer.commands(), [&GET[..], &["mcp", "remove", "shotcraft"][..], &GET[..]]);

        computer.codex_has_another();
        assert_eq!(agents.connection(Agent::Codex).unwrap(), Connection::Off);
        assert_eq!(agents.disconnect(Agent::Codex).unwrap(), Connection::None);
    }

    #[test]
    fn another_path_is_shown_and_replaced() {
        let computer = Computer::new("other");
        let agents = &computer.agents;
        computer.install("bin", "claude", CLAUDE);
        computer.install("bin", "codex", CODEX);
        let old = json!({"command": "/old/shotcraft", "args": ["mcp"]});
        computer.claude_has(&old);
        std::fs::write(computer.dir.join("codex").join("list"), json!({"enabled": true, "transport": old}).to_string()).unwrap();
        for agent in [Agent::ClaudeCode, Agent::Codex] {
            assert_eq!(agents.connection(agent).unwrap(), Connection::Other("/old/shotcraft".into()));
        }
        computer.commands();

        // Claude Code refuses to add a name twice.
        computer.next(json!({"mcpServers": {"shotcraft": computer.ours()}}));
        assert_eq!(agents.connect(Agent::ClaudeCode).unwrap(), Connection::ThisCopy);
        assert_eq!(computer.commands().iter().map(|command| command[1].clone()).collect::<Vec<_>>(), ["remove", "add"]);
        let text = computer.codex_has_another();
        assert_eq!(agents.connect(Agent::Codex).unwrap(), Connection::ThisCopy);
        assert!(computer.commands().iter().all(|command| command[1] == "get"), "its commands would drop the rest of the entry");
        let path = toml_edit::value(computer.path()).to_string();
        let new = text.replace("\"/old/shotcraft\"", path.trim()).replacen("enabled = false", "enabled = true", 1);
        assert_eq!(std::fs::read_to_string(agents.codex_list()).unwrap(), new);

        computer.codex_has_another();
        std::fs::write(agents.codex_list(), "mcp_servers = { shotcraft = { command = \"/old/shotcraft\", cwd = \"/x\" } }\n").unwrap();
        assert_eq!(agents.connect(Agent::Codex).unwrap(), Connection::ThisCopy);
        let new = format!("mcp_servers = {{ shotcraft = {{ command = {}, cwd = \"/x\" , args = [\"mcp\"] }} }}\n", path.trim());
        assert_eq!(std::fs::read_to_string(agents.codex_list()).unwrap(), new);
    }

    #[test]
    fn an_entry_that_would_lose_something_stays() {
        let computer = Computer::new("own settings");
        let agents = &computer.agents;
        computer.install("bin", "claude", CLAUDE);
        computer.claude_has(&json!({"command": "/old/shotcraft", "args": ["mcp"], "env": {"KEY": "b"}}));
        let why = problem(agents.connect(Agent::ClaudeCode));
        assert!(matches!(&why, Problem::OwnSettings { path, .. } if *path == agents.claude_list()), "{why:?}");
        assert!(computer.commands().is_empty());
        assert!(has_more(&json!({"command": "/x", "headersHelper": "y"})) && has_more(&json!("x")));

        computer.install("bin", "codex", CODEX);
        computer.codex_has_another();
        let text = "[mcp_servers.shotcraft]\nurl = \"https://example.com\"\n";
        std::fs::write(agents.codex_list(), text).unwrap();
        let why = problem(agents.connect(Agent::Codex));
        assert!(matches!(&why, Problem::OwnSettings { path, .. } if *path == agents.codex_list()), "{why:?}");
        assert_eq!(std::fs::read_to_string(agents.codex_list()).unwrap(), text);
        // Codex cannot read what ShotCraft has written.
        let text = computer.codex_has_another();
        computer.next(json!({"enabled": true, "transport": {"command": "/old/shotcraft", "args": ["mcp"]}}));
        assert!(matches!(problem(agents.connect(Agent::Codex)), Problem::NotSaved(Agent::Codex)));
        assert_eq!(std::fs::read_to_string(agents.codex_list()).unwrap(), text);
    }

    #[test]
    fn a_command_that_fails_says_why() {
        let computer = Computer::new("fails");
        let agents = &computer.agents;
        assert!(matches!(problem(agents.connect(Agent::ClaudeCode)), Problem::Gone(Agent::ClaudeCode)));
        computer.install("bin", "claude", StandIn { add: FAIL, ..CLAUDE });
        let refused = problem(agents.connect(Agent::ClaudeCode));
        assert_eq!(refused.to_string(), "Claude Code reported a problem. Solve it, then try again. It said: the disk is full");
        computer.install("bin", "claude", StandIn { add: NOTHING, ..CLAUDE });
        assert!(matches!(problem(agents.connect(Agent::ClaudeCode)), Problem::NotSaved(Agent::ClaudeCode)));
        computer.install("bin", "codex", StandIn { get: FAIL, ..CODEX });
        assert!(matches!(problem(agents.connection(Agent::Codex)), Problem::Refused { .. }), "not the same as not connected");
        std::fs::write(computer.dir.join("claude").join(".claude.json"), "{").unwrap();
        assert!(matches!(problem(agents.connection(Agent::ClaudeCode)), Problem::Unreadable { .. }));
        std::fs::write(agents.claude_list(), "\n").unwrap();
        assert_eq!(agents.connection(Agent::ClaudeCode).unwrap(), Connection::None, "an empty file");
        std::fs::remove_file(agents.claude_list()).unwrap();
        std::fs::create_dir(agents.claude_list()).unwrap();
        assert!(matches!(problem(agents.connection(Agent::ClaudeCode)), Problem::Unreadable { .. }), "not the same as no file");
        let left: Vec<_> = std::fs::read_dir(&agents.run_dir).unwrap().map(|file| file.unwrap().file_name()).collect();
        assert!(left.iter().all(|name| name.to_string_lossy().ends_with(".lock")), "no output is left behind: {left:?}");

        let long = Output { success: false, out: "word ".repeat(100), err: String::new() };
        let Err(Problem::Refused { said, .. }) = checked(Agent::Codex, long) else { panic!() };
        assert!(said.len() < 310 && said.ends_with('…'), "{said}");
    }

    #[test]
    fn a_command_that_hangs_ends_with_all_it_started() {
        let mut computer = Computer::new("hangs");
        computer.agents.limit = Duration::from_secs(2);
        computer.install("bin", "claude", StandIn { add: HANG, ..CLAUDE });
        let start = Instant::now();
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Timeout { .. }));
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
        if cfg!(unix) {
            let pid = std::fs::read_to_string(computer.dir.join("bin").join("pid")).unwrap();
            let running = || Command::new("kill").args(["-0", pid.trim()]).stderr(Stdio::null()).status().unwrap().success();
            // It is gone once the system has cleared it up.
            let end = Instant::now() + Duration::from_secs(5);
            while running() {
                assert!(Instant::now() < end, "the program it started still runs");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_knows_the_other_folders() {
        let mut computer = Computer::new("shell");
        computer.install("nvm", "codex", CODEX);
        let shell = computer.dir.join("my shell");
        let folder = computer.dir.join("nvm");
        // It prints something of its own and leaves a program running that keeps its output open.
        let script =
            format!("#!/bin/sh\necho welcome\nsleep 5 &\n[ \"$1 $2 $3\" = '-i -l -c' ] && export PATH=\"{}:$PATH\"\neval \"$4\"\necho bye\n", folder.display());
        executable(&shell, &script);
        computer.agents.shell = Some(shell.clone());
        let start = Instant::now();
        assert_eq!(computer.agents.program_of(Agent::Codex), Some(folder.join("codex")));
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

        executable(&shell, "#!/bin/sh\nsleep 60\n");
        computer.agents.shell_folders = OnceLock::new();
        computer.agents.limit = Duration::from_millis(300);
        assert_eq!(computer.agents.program_of(Agent::Codex), None);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn another_copy_stays_until_this_one_is_in_its_place() {
        let mut computer = Computer::new("restore");
        let old = json!({"type": "stdio", "command": "/old/my shotcraft", "args": ["it's \"b\""], "env": {}});
        let list = |computer: &Computer| read_list(&computer.agents.claude_list()).unwrap()["mcpServers"]["shotcraft"].clone();

        computer.claude_has(&old);
        computer.install("bin", "claude", StandIn { add: FAIL, ..CLAUDE });
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Refused { .. }));
        assert_eq!(list(&computer), old);
        assert_eq!(computer.commands().last().unwrap(), &["mcp", "add-json", "--scope", "user", "shotcraft", "-"]);

        computer.install("bin", "claude", StandIn { remove: FAIL, ..CLAUDE });
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Refused { .. }));
        assert_eq!(list(&computer), old);
        assert_eq!(computer.commands().iter().map(|command| command[1].clone()).collect::<Vec<_>>(), ["remove"], "it never went");

        computer.install("bin", "claude", StandIn { add: FAIL, add_json: FAIL, ..CLAUDE });
        let lost = problem(computer.agents.connect(Agent::ClaudeCode));
        assert!(matches!(&lost, Problem::NotRestored { why, .. } if why.contains("the disk is full")), "{lost:?}");
        assert_eq!(computer.agents.connection(Agent::ClaudeCode).unwrap(), Connection::None);

        computer.claude_has(&old);
        computer.agents.limit = Duration::from_secs(2);
        computer.install("bin", "claude", StandIn { add: HANG, ..CLAUDE });
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Timeout { .. }));
        assert_eq!(list(&computer), old);
    }

    #[test]
    fn a_change_that_is_saved_too_late_still_counts() {
        let mut computer = Computer::new("late");
        computer.claude_has(&json!({"command": "/old/shotcraft", "args": ["mcp"]}));
        computer.agents.limit = Duration::from_secs(2);
        computer.next(json!({"mcpServers": {"shotcraft": computer.ours()}}));
        let saves_and_hangs = [
            "cp \"$here/new\" \"$CLAUDE_CONFIG_DIR/.claude.json\"; sleep 60",
            "copy /y \"%here%new\" \"%CLAUDE_CONFIG_DIR%\\.claude.json\" >nul& ping -n 60 127.0.0.1 >nul",
        ];
        computer.install("bin", "claude", StandIn { add: saves_and_hangs, ..CLAUDE });
        assert_eq!(computer.agents.connect(Agent::ClaudeCode).unwrap(), Connection::ThisCopy);
    }

    #[cfg(unix)]
    #[test]
    fn an_old_claude_code_gets_the_entry_as_an_argument() {
        let computer = Computer::new("old claude");
        let old = json!({"type": "stdio", "command": "/old/shotcraft", "args": ["mcp"], "env": {}});
        computer.claude_has(&old);
        let add_json = ["[ \"$6\" != - ] && printf '{\"mcpServers\": {\"shotcraft\": %s}}' \"$6\" > \"$CLAUDE_CONFIG_DIR/.claude.json\"", ""];
        computer.install("bin", "claude", StandIn { add: FAIL, add_json, ..CLAUDE });
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Refused { .. }));
        assert_eq!(read_list(&computer.agents.claude_list()).unwrap()["mcpServers"]["shotcraft"], old);
    }

    #[cfg(unix)]
    #[test]
    fn an_agent_gets_the_node_of_the_terminal() {
        let mut computer = Computer::new("node");
        computer.install("bin", "codex", StandIn { get: ["node", ""], ..CODEX });
        executable(&computer.dir.join("bin").join("node"), "#!/bin/sh\necho too old >&2; exit 1\n");
        let nvm = computer.dir.join("nvm");
        std::fs::create_dir_all(&nvm).unwrap();
        executable(&nvm.join("node"), "#!/bin/sh\necho '{\"enabled\": true}'\n");
        let shell = computer.dir.join("shell");
        executable(&shell, &format!("#!/bin/sh\necho shotcraft-path\necho '{}'\n", nvm.display()));
        computer.agents.shell = Some(shell);
        assert_eq!(computer.agents.connection(Agent::Codex).unwrap(), Connection::None);
    }

    #[test]
    fn the_settings_are_where_the_variables_say() {
        let path = std::env::join_paths([std::env::temp_dir(), "relative".into()]).unwrap();
        let var = |name: &str| match name {
            "CLAUDE_CONFIG_DIR" => Some("my claude".into()),
            "CODEX_HOME" => Some("".into()),
            "SHELL" => Some("/bin/my shell".into()),
            "PATH" => Some(path.clone()),
            _ => None,
        };
        let here = std::env::current_dir().unwrap();
        let agents = Agents::new(None, true, var);
        assert_eq!((agents.claude_dir, agents.codex_dir), (Some(here.join("my claude")), None), "the commands run in another folder");
        assert_eq!(agents.shell, Some("/bin/my shell".into()));
        assert_eq!(agents.folders[0], std::env::temp_dir());
        assert!(agents.folders.contains(&agents.home.join(".local").join("bin")) && agents.folders.iter().all(|folder| folder.is_absolute()));
        assert!(!agents.scratch);

        let agents = Agents::new(Some("scratch".into()), false, var);
        assert_eq!((&agents.home, agents.shell, agents.scratch), (&here.join("scratch"), None, true));
        assert_eq!([agents.claude_dir, agents.codex_dir], [".claude", ".codex"].map(|dir| Some(here.join("scratch").join(dir))));
        assert!(cursor_apps(&here, [None, Some("files".into())]).contains(&Path::new("files").join("cursor").join("Cursor.exe")));
    }

    #[cfg(unix)]
    #[test]
    fn only_a_file_that_runs_is_a_program() {
        let computer = Computer::new("programs");
        let [folder, text, real] = ["folder", "text", "real"].map(|name| computer.dir.join(name));
        std::fs::create_dir_all(folder.join("claude")).unwrap();
        std::fs::create_dir_all(&text).unwrap();
        std::fs::write(text.join("claude"), "").unwrap();
        assert_eq!(find_program(&[folder.clone(), text.clone()], "claude"), None);
        computer.install("real", "claude", CLAUDE);
        assert_eq!(find_program(&[folder, text, real.clone()], "claude"), Some(real.join("claude")));
    }

    #[test]
    fn another_window_waits_for_a_change() {
        let mut computer = Computer::new("waits");
        computer.agents.limit = Duration::from_millis(150);
        let start = Instant::now();
        computer.agents.find();
        assert!(start.elapsed() < Duration::from_millis(450), "{:?}", start.elapsed());
        computer.install("bin", "claude", CLAUDE);
        let change = computer.agents.alone(Agent::ClaudeCode);
        assert!(change.is_some());
        computer.agents.alone(Agent::Codex).unwrap(); // has a list of its own
        let start = Instant::now();
        computer.agents.find();
        assert!((450..10_000).contains(&start.elapsed().as_millis()), "no longer than a change can take: {:?}", start.elapsed());
        assert!(computer.agents.alone(Agent::ClaudeCode).is_none());
        drop(change);
        let start = Instant::now();
        computer.agents.find();
        assert!(start.elapsed() < Duration::from_millis(450), "{:?}", start.elapsed());
    }

    /// Stands in for the program that opens links.
    #[cfg(unix)]
    fn opener(computer: &Computer, script: &str) {
        let name = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        executable(&computer.dir.join("bin").join(name), &format!("#!/bin/sh\nhere=\"${{0%/*}}\"\n{script}\n"));
    }

    #[cfg(unix)]
    #[test]
    fn cursor_opens_its_link_and_stays_open() {
        let mut computer = Computer::new("link");
        let mime = computer.dir.join("bin").join("xdg-mime");
        computer.agents.scratch = false;
        executable(&mime, "#!/bin/sh\n");
        assert!(computer.agents.find().is_empty());
        executable(&mime, "#!/bin/sh\n[ \"$*\" = 'query default x-scheme-handler/cursor' ] && echo cursor.desktop\n");
        assert_eq!(computer.agents.find().len(), 1, "the desktop knows it");
        std::fs::remove_file(&mime).unwrap();
        std::fs::create_dir(computer.dir.join("Cursor.app")).unwrap();
        assert_eq!(computer.agents.find().len(), 1, "it is in its folder");

        opener(&computer, "exit 1");
        assert!(matches!(problem(computer.agents.connect(Agent::Cursor)), Problem::NotOpened(Agent::Cursor)));
        computer.agents.limit = Duration::from_millis(300);
        opener(&computer, "sleep 1; for link; do :; done; echo \"$link\" > \"$here/part\"; mv \"$here/part\" \"$here/link\"");
        assert_eq!(computer.agents.connect(Agent::Cursor).unwrap(), Connection::None, "Cursor still asks the user");
        let (link, end) = (computer.dir.join("bin").join("link"), Instant::now() + Duration::from_secs(8));
        while !link.exists() {
            assert!(Instant::now() < end, "the app was ended");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(link).unwrap().trim(), cursor_link(&computer.ours()));
    }

    #[test]
    fn cursor_starts_this_copy_instead_of_another() {
        let mut computer = Computer::new("cursor other");
        computer.agents.scratch = false;
        std::fs::create_dir(computer.dir.join("Cursor.app")).unwrap();
        let (agents, ours) = (&computer.agents, computer.ours());
        let list = agents.cursor_list();
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        let connected = |old: Value| {
            std::fs::write(&list, json!({"mcpServers": {"zoo": {}, "shotcraft": old, "abc": {}}}).to_string()).unwrap();
            assert!(matches!(agents.connection(Agent::Cursor).unwrap(), Connection::Other(_)));
            assert_eq!(agents.connect(Agent::Cursor).unwrap(), Connection::ThisCopy);
            read_list(&list).unwrap().to_string()
        };
        let expected = |entry: Value| json!({"mcpServers": {"zoo": {}, "shotcraft": entry, "abc": {}}}).to_string();
        let old = json!({"type": "stdio", "command": "/old", "args": [], "env": {"A": "b"}});
        assert_eq!(connected(old), expected(json!({"type": "stdio", "command": ours["command"], "args": ours["args"], "env": {"A": "b"}})));
        assert_eq!(connected(json!({"url": "https://x.test"})), expected(ours.clone()));
    }

    #[test]
    fn cursor_gets_a_link_and_loses_only_our_entry() {
        let computer = Computer::new("cursor");
        let agents = &computer.agents;
        std::fs::create_dir(computer.dir.join("Cursor.app")).unwrap();
        assert!(matches!(problem(agents.connect(Agent::Cursor)), Problem::Gone(Agent::Cursor)), "a scratch run leaves the user's Cursor alone");
        let link = cursor_link(&computer.ours());
        let config = link.strip_prefix("cursor://anysphere.cursor-deeplink/mcp/install?name=shotcraft&config=").unwrap();
        assert!(config.chars().all(|c| c.is_ascii_alphanumeric() || c == '%'), "{config}");
        let config = STANDARD.decode(config.replace("%2B", "+").replace("%2F", "/").replace("%3D", "=")).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&config).unwrap(), computer.ours());

        let list = agents.cursor_list();
        std::fs::create_dir_all(list.parent().unwrap()).unwrap();
        assert_eq!(agents.disconnect(Agent::Cursor).unwrap(), Connection::None, "there is no list yet");
        let servers = |ours: &str| {
            format!("{{\n  \"mcpServers\": {{\n    \"zoo\": {{\n      \"url\": \"https://x.test\"\n    }},{ours}\n    \"abc\": {{}}\n  }},\n  \"a\": 1\n}}\n")
        };
        std::fs::write(&list, servers(&format!("\n    \"shotcraft\": {},", computer.ours()))).unwrap();
        assert_eq!(agents.connection(Agent::Cursor).unwrap(), Connection::ThisCopy);
        assert_eq!(agents.disconnect(Agent::Cursor).unwrap(), Connection::None);
        assert_eq!(std::fs::read_to_string(&list).unwrap(), servers(""));
    }

    #[test]
    fn the_setup_starts_this_program() {
        let mut computer = Computer::new("setup");
        let setup = |computer: &Computer| serde_json::from_str::<Value>(&computer.agents.setup().unwrap()).unwrap()["mcpServers"]["shotcraft"].clone();
        assert_eq!(setup(&computer), json!({"command": computer.path(), "args": ["mcp"]}));
        computer.agents.unpack = true;
        assert_eq!(setup(&computer)["args"], json!(["--appimage-extract-and-run", "mcp"]));
        computer.agents.program = "/private/var/folders/x/AppTranslocation/1/d/ShotCraft.app/Contents/MacOS/shotcraft".into();
        assert!(matches!(problem(computer.agents.setup()), Problem::TemporaryFolder));
    }
}
