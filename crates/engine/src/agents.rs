//! Connects ShotCraft to the agents on this computer, so that they start `shotcraft mcp`. Every agent keeps a list of
//! such servers. Claude Code and Codex change theirs with a command, because their running sessions write the same
//! files. Cursor has a link for it and asks the user itself.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use crate::share::{UNPACK, lasting_program, nanos};
use crate::{Result, config, doc};

/// ShotCraft's name in the lists of the agents.
const NAME: &str = "shotcraft";

/// For a command that changes a list. Claude Code itself waits up to 20 seconds while other sessions write the file.
const CHANGE_LIMIT: Duration = Duration::from_secs(40);

/// For everything the list of agents waits for.
const LOOK_LIMIT: Duration = Duration::from_secs(10);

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
    /// Folders of programs. An app that was not started from a terminal does not get the ones the user has set up there.
    folders: Vec<PathBuf>,
    /// Knows the user's own folders.
    shell: Option<PathBuf>,
    /// Those folders, once the shell has been asked.
    shell_folders: OnceLock<Vec<PathBuf>>,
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
    pub fn here() -> Self {
        let scratch = config::home_override().map(|dir| std::path::absolute(&dir).unwrap_or(dir));
        let home = scratch.clone().or_else(dirs::home_dir).unwrap_or_default();
        // A scratch run ignores the variables, which name the user's own settings.
        let dir = |var, name| match &scratch {
            Some(scratch) => Some(scratch.join(name)),
            None => std::env::var_os(var).filter(|dir| !dir.is_empty()).map(PathBuf::from),
        };
        let mut folders = usual_folders(&home);
        folders.extend(std::env::var_os("PATH").iter().flat_map(std::env::split_paths).filter(|folder| folder.is_absolute()));
        let default_shell = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" };
        let shell = std::env::var_os("SHELL").filter(|shell| !shell.is_empty()).unwrap_or_else(|| default_shell.into());
        let (program, unpack) = lasting_program().unwrap_or_else(|_| (NAME.into(), false));
        Self {
            folders,
            // On Windows, every app gets the folders the user has set up.
            shell: (!cfg!(windows)).then(|| shell.into()),
            shell_folders: OnceLock::new(),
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
        Agent::ALL.into_iter().filter(|&agent| self.has(agent)).map(|agent| (agent, self.connection(agent))).collect()
    }

    pub fn connection(&self, agent: Agent) -> Result<Connection> {
        let list = match agent {
            Agent::ClaudeCode => read_list(&self.claude_list())?,
            Agent::Cursor => read_list(&self.cursor_list())?,
            // Its file is TOML. `list` would do as well, but it contacts every server that has a web address.
            Agent::Codex => {
                let found = self.run(agent, ["mcp", "get", NAME, "--json"], LOOK_LIMIT)?;
                if !found.success && found.err.contains("No MCP server named") {
                    return Ok(Connection::None);
                }
                let entry: Value = serde_json::from_str(&checked(agent, found)?.out).map_err(|e| Problem::Refused { agent, said: e.to_string() })?;
                if entry["enabled"] == false {
                    return Ok(Connection::None);
                }
                json!({"mcpServers": {NAME: entry["transport"]}})
            }
        };
        let entry = &list["mcpServers"][NAME];
        if entry.is_null() {
            return Ok(Connection::None);
        }
        let ours = self.entry().is_ok_and(|ours| ours["command"] == entry["command"] && ours["args"] == entry["args"]);
        let starts = entry["command"].as_str().or(entry["url"].as_str()).unwrap_or_default();
        Ok(if ours { Connection::ThisCopy } else { Connection::Other(starts.to_owned()) })
    }

    /// Adds this copy to the agent's list, in place of another one. Returns what the list says then. Cursor asks the
    /// user first, so its list is still the same.
    pub fn connect(&self, agent: Agent) -> Result<Connection> {
        let entry = self.entry()?;
        if !self.has(agent) {
            return Err(Problem::Gone(agent).into());
        }
        match self.connection(agent)? {
            Connection::ThisCopy => return Ok(Connection::ThisCopy),
            // Codex replaces an entry. Claude Code refuses to.
            Connection::Other(_) if agent != Agent::Codex => drop(self.disconnect(agent)?),
            _ => {}
        }
        let add: &[&str] = match agent {
            Agent::ClaudeCode => &["mcp", "add", "--scope", "user", NAME, "--"],
            Agent::Codex => &["mcp", "add", NAME, "--"],
            Agent::Cursor => {
                open_link(&cursor_link(&entry))?;
                return self.connection(agent);
            }
        };
        let command = std::iter::once(&entry["command"]).chain(entry["args"].as_array().into_iter().flatten()).filter_map(Value::as_str);
        checked(agent, self.run(agent, add.iter().copied().chain(command), self.limit)?)?;
        self.saved(agent, |now| *now == Connection::ThisCopy)
    }

    /// Takes ShotCraft off the agent's list, whichever copy is on it.
    pub fn disconnect(&self, agent: Agent) -> Result<Connection> {
        if self.connection(agent)? == Connection::None {
            return Ok(Connection::None);
        }
        match agent {
            Agent::ClaudeCode => drop(checked(agent, self.run(agent, ["mcp", "remove", "--scope", "user", NAME], self.limit)?)?),
            Agent::Codex => drop(checked(agent, self.run(agent, ["mcp", "remove", NAME], self.limit)?)?),
            // It has no command or link for this.
            Agent::Cursor => remove_from_list(&self.cursor_list())?,
        }
        self.saved(agent, |now| *now == Connection::None)
    }

    /// The setup in the form most agents take it, for one that is not on the list.
    pub fn setup(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&json!({"mcpServers": {NAME: self.entry()?}}))?)
    }

    /// Older versions of Claude Code report success even if they could not write the file.
    fn saved(&self, agent: Agent, expected: impl Fn(&Connection) -> bool) -> Result<Connection> {
        let now = self.connection(agent)?;
        if expected(&now) { Ok(now) } else { Err(Problem::NotSaved(agent).into()) }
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

    fn cursor_list(&self) -> PathBuf {
        self.home.join(".cursor").join("mcp.json")
    }

    fn has(&self, agent: Agent) -> bool {
        match agent {
            Agent::Cursor => !self.scratch && has_cursor(&self.home),
            _ => self.program_of(agent).is_some(),
        }
    }

    fn program_of(&self, agent: Agent) -> Option<PathBuf> {
        let name = if agent == Agent::ClaudeCode { "claude" } else { "codex" };
        find_program(&self.folders, name).or_else(|| find_program(self.shell_folders(), name))
    }

    /// The folders of programs in the user's terminal. Settings of version managers, such as nvm, are often only in
    /// the file for interactive shells.
    fn shell_folders(&self) -> &[PathBuf] {
        const MARK: &str = "shotcraft-path";
        self.shell_folders.get_or_init(|| {
            let Some(shell) = &self.shell else { return Vec::new() };
            let mut ask = Command::new(shell);
            ask.args(["-i", "-l", "-c", &format!("echo {MARK}; printenv PATH")]).current_dir(&self.home);
            let said = finish(&mut ask, self.limit.min(LOOK_LIMIT)).ok().flatten().map(|said| said.out).unwrap_or_default();
            // The user's own settings can print something too, before and after.
            let path = said.lines().skip_while(|line| *line != MARK).nth(1).unwrap_or_default();
            std::env::split_paths(path).filter(|folder| folder.is_absolute()).collect()
        })
    }

    fn run<'a>(&self, agent: Agent, args: impl IntoIterator<Item = &'a str>, limit: Duration) -> Result<Output, Problem> {
        let program = self.program_of(agent).ok_or(Problem::Gone(agent))?;
        // One that npm has installed is a script for node, which can be in a folder only the shell knows.
        if is_script(&program) && find_program(&self.folders, "node").is_none() {
            self.shell_folders();
        }
        let folders = program.parent().into_iter().chain(self.folders.iter().chain(self.shell_folders.get().into_iter().flatten()).map(PathBuf::as_path));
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
        finish(&mut command, limit).map_err(|source| Problem::Start { agent, source })?.ok_or(Problem::Timeout { agent, limit })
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

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}

fn is_script(path: &Path) -> bool {
    let mut start = [0; 2];
    std::fs::File::open(path).and_then(|mut file| std::io::Read::read_exact(&mut file, &mut start)).is_ok() && start == *b"#!"
}

/// Cursor is called Grok Build since November 2026. New copies have that name, older ones keep theirs.
#[cfg(target_os = "macos")]
fn has_cursor(home: &Path) -> bool {
    let folders = ["/Applications".into(), home.join("Applications")];
    folders.iter().any(|folder: &PathBuf| ["Cursor.app", "Grok Build.app"].iter().any(|app| folder.join(app).is_dir()))
}

/// The file has kept its name, although Cursor is called Grok Build since November 2026.
#[cfg(windows)]
fn has_cursor(_home: &Path) -> bool {
    let folders = [dirs::data_local_dir().map(|dir| dir.join("Programs")), std::env::var_os("ProgramFiles").map(PathBuf::from)];
    folders.iter().flatten().any(|folder| folder.join("cursor").join("Cursor.exe").is_file())
}

/// It can be a package or an AppImage in any folder, but its links have to open.
#[cfg(target_os = "linux")]
fn has_cursor(_home: &Path) -> bool {
    let mut ask = Command::new("xdg-mime");
    finish(ask.args(["query", "default", "x-scheme-handler/cursor"]), LOOK_LIMIT).is_ok_and(|said| said.is_some_and(|said| !said.out.trim().is_empty()))
}

/// See <https://docs.grok.com/build/agents-window/mcp/install-links>.
fn cursor_link(entry: &Value) -> String {
    let config = STANDARD.encode(entry.to_string()).replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
    format!("cursor://anysphere.cursor-deeplink/mcp/install?name={NAME}&config={config}")
}

fn open_link(link: &str) -> Result<(), Problem> {
    let (program, args): (_, &[&str]) = if cfg!(target_os = "macos") {
        // Its identifier, so that no other app can take the link.
        ("open", &["-b", "com.todesktop.230313mzl4w4u92"])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let opened = finish(Command::new(program).args(args).arg(link), LOOK_LIMIT);
    // On Linux, the command can last as long as the app it has started.
    if opened.is_ok_and(|said| said.is_none_or(|said| said.success)) { Ok(()) } else { Err(Problem::NotOpened(Agent::Cursor)) }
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

fn remove_from_list(path: &Path) -> Result<()> {
    let mut list = read_list(path)?;
    if let Some(servers) = list["mcpServers"].as_object_mut() {
        servers.shift_remove(NAME);
    }
    // The file can be a link to one the user keeps elsewhere.
    doc::write_atomic(&std::fs::canonicalize(path)?, format!("{}\n", serde_json::to_string_pretty(&list)?).as_bytes())?;
    Ok(())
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
fn finish(command: &mut Command, limit: Duration) -> std::io::Result<Option<Output>> {
    let dir = config::run_dir();
    std::fs::create_dir_all(&dir)?;
    let [out, err] = ["out", "err"].map(|kind| dir.join(format!("agent-{}-{}.{kind}", std::process::id(), nanos())));
    let mut run = || {
        command.stdin(Stdio::null()).stdout(std::fs::File::create(&out)?).stderr(std::fs::File::create(&err)?);
        let mut child = on_its_own(command).spawn()?;
        let end = Instant::now() + limit;
        loop {
            if let Some(status) = child.try_wait()? {
                let text = |path| std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
                return Ok(Some(Output { success: status.success(), out: text(&out), err: text(&err) }));
            }
            if Instant::now() >= end {
                end_all(&mut child);
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let result = run();
    for file in [&out, &err] {
        let _ = std::fs::remove_file(file);
    }
    result
}

/// In a process group of its own, so that `end_all` can end it with everything it has started.
#[cfg(unix)]
fn on_its_own(command: &mut Command) -> &mut Command {
    use std::os::unix::process::CommandExt;
    command.process_group(0)
}

/// Without the terminal window that Windows opens for such a program.
#[cfg(windows)]
fn on_its_own(command: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW)
}

/// Ends a command and what it has started. An agent from npm is only a small program that starts the real one.
fn end_all(child: &mut Child) {
    let id = child.id();
    let (program, args) = if cfg!(windows) {
        ("taskkill", vec!["/T".to_owned(), "/F".to_owned(), "/PID".to_owned(), id.to_string()])
    } else {
        ("kill", vec!["-KILL".to_owned(), "--".to_owned(), format!("-{id}")])
    };
    let _ = on_its_own(Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())).status();
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::*;

    /// A computer in a folder of its own, with stand-ins for the agents. Its paths have spaces.
    struct Computer {
        dir: PathBuf,
        agents: Agents,
        /// Linux does not start a program while another thread, which is just starting one, still has it open.
        _alone: MutexGuard<'static, ()>,
    }

    impl Drop for Computer {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Writes down its arguments, then does what `add`, `remove` and `get` say: the lines of a script, for Unix and Windows.
    #[derive(Default)]
    struct StandIn {
        add: [&'static str; 2],
        remove: [&'static str; 2],
        get: [&'static str; 2],
    }

    const FAIL: [&str; 2] = ["echo 'the disk  is full' >&2; exit 3", "echo the disk  is full>&2& exit /b 3"];
    const HANG: [&str; 2] = ["sh -c 'echo $$ > \"$here/pid\"; exec sleep 60'; true", "ping -n 60 127.0.0.1 >nul"];
    const NOTHING: [&str; 2] = ["true", "rem"];

    const CLAUDE: StandIn = StandIn {
        add: ["cp \"$here/new\" \"$CLAUDE_CONFIG_DIR/.claude.json\"", "copy /y \"%here%new\" \"%CLAUDE_CONFIG_DIR%\\.claude.json\" >nul"],
        remove: ["echo '{}' > \"$CLAUDE_CONFIG_DIR/.claude.json\"", "echo {}>\"%CLAUDE_CONFIG_DIR%\\.claude.json\""],
        get: NOTHING,
    };

    const CODEX: StandIn = StandIn {
        add: ["cp \"$here/new\" \"$CODEX_HOME/list\"", "copy /y \"%here%new\" \"%CODEX_HOME%\\list\" >nul"],
        remove: ["rm \"$CODEX_HOME/list\"", "del \"%CODEX_HOME%\\list\""],
        get: [
            "if [ -f \"$CODEX_HOME/list\" ]; then cat \"$CODEX_HOME/list\"; else echo \"Error: No MCP server named 'shotcraft' found.\" >&2; exit 1; fi",
            "if exist \"%CODEX_HOME%\\list\" (type \"%CODEX_HOME%\\list\") else (echo Error: No MCP server named 'shotcraft' found.>&2& exit /b 1)",
        ],
    };

    impl Computer {
        fn new(test: &str) -> Self {
            static ALONE: Mutex<()> = Mutex::new(());
            let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = std::env::temp_dir().join(format!("shotcraft agents {test} {}", std::process::id()));
            for folder in ["bin", "claude", "codex", "home"] {
                std::fs::create_dir_all(dir.join(folder)).unwrap();
            }
            let agents = Agents {
                home: dir.join("home"),
                // The system's own hold what the stand-ins use.
                folders: vec![dir.join("bin"), "/usr/bin".into(), "/bin".into(), r"C:\Windows\System32".into()],
                shell: None,
                shell_folders: OnceLock::new(),
                claude_dir: Some(dir.join("claude")),
                codex_dir: Some(dir.join("codex")),
                program: dir.join("My Apps").join("shotcraft"),
                unpack: false,
                limit: Duration::from_secs(20),
                scratch: true,
            };
            Self { dir, agents, _alone: alone }
        }

        fn install(&self, folder: &str, name: &str, StandIn { add, remove, get }: StandIn) {
            let folder = self.dir.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            if cfg!(windows) {
                let labels = format!(":add\n{}\nexit /b\n:remove\n{}\nexit /b\n:get\n{}\nexit /b\n", add[1], remove[1], get[1]);
                let script = format!(
                    "@echo off\nset \"here=%~dp0\"\nset \"what=%~2\"\n:next\nif \"%~1\"==\"\" goto done\n>>\"%here%args\" echo(%~1\nshift\ngoto next\n:done\n>>\"%here%args\" echo(\ngoto %what%\n{labels}"
                );
                return std::fs::write(folder.join(format!("{name}.cmd")), script.replace('\n', "\r\n")).unwrap();
            }
            let case = format!("add) {} ;;\nremove) {} ;;\nget) {} ;;", add[0], remove[0], get[0]);
            let script = format!(
                "#!/bin/sh\nexport here=\"${{0%/*}}\"\nfor arg; do echo \"$arg\"; done >> \"$here/args\"\necho >> \"$here/args\"\ncase \"$2\" in\n{case}\nesac\n"
            );
            executable(&folder.join(name), &script);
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
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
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

        let off = json!({"name": "shotcraft", "enabled": false, "transport": computer.ours()});
        std::fs::write(computer.dir.join("codex").join("list"), off.to_string()).unwrap();
        assert_eq!(agents.connection(Agent::Codex).unwrap(), Connection::None, "turned off in Codex");
    }

    #[test]
    fn another_path_is_shown_and_replaced() {
        let computer = Computer::new("other");
        let agents = &computer.agents;
        computer.install("bin", "claude", CLAUDE);
        computer.install("bin", "codex", CODEX);
        let old = json!({"command": "/old/shotcraft", "args": ["mcp"]});
        std::fs::write(computer.dir.join("claude").join(".claude.json"), json!({"mcpServers": {"shotcraft": old}}).to_string()).unwrap();
        std::fs::write(computer.dir.join("codex").join("list"), json!({"enabled": true, "transport": old}).to_string()).unwrap();
        for agent in [Agent::ClaudeCode, Agent::Codex] {
            assert_eq!(agents.connection(agent).unwrap(), Connection::Other("/old/shotcraft".into()));
        }
        computer.commands();

        // Claude Code refuses to add a name twice.
        computer.next(json!({"mcpServers": {"shotcraft": computer.ours()}}));
        assert_eq!(agents.connect(Agent::ClaudeCode).unwrap(), Connection::ThisCopy);
        assert_eq!(computer.commands().iter().map(|command| command[1].clone()).collect::<Vec<_>>(), ["remove", "add"]);
        computer.next(json!({"enabled": true, "transport": computer.ours()}));
        assert_eq!(agents.connect(Agent::Codex).unwrap(), Connection::ThisCopy);
        assert!(computer.commands().iter().all(|command| command[1] != "remove"));
    }

    #[test]
    fn a_command_that_fails_says_why() {
        let computer = Computer::new("fails");
        let agents = &computer.agents;
        assert!(matches!(problem(agents.connect(Agent::ClaudeCode)), Problem::Gone(Agent::ClaudeCode)));
        computer.install("bin", "claude", StandIn { add: FAIL, ..CLAUDE });
        let refused = problem(agents.connect(Agent::ClaudeCode));
        assert!(matches!(&refused, Problem::Refused { said, .. } if said == "the disk is full"), "{refused:?}");
        computer.install("bin", "claude", StandIn { add: NOTHING, ..CLAUDE });
        assert!(matches!(problem(agents.connect(Agent::ClaudeCode)), Problem::NotSaved(Agent::ClaudeCode)));
        computer.install("bin", "codex", StandIn { get: FAIL, ..CODEX });
        assert!(matches!(problem(agents.connection(Agent::Codex)), Problem::Refused { .. }), "not the same as not connected");
        std::fs::write(computer.dir.join("claude").join(".claude.json"), "{").unwrap();
        assert!(matches!(problem(agents.connection(Agent::ClaudeCode)), Problem::Unreadable { .. }));
        let left = std::fs::read_dir(config::run_dir()).into_iter().flatten().flatten();
        let ours = format!("agent-{}-", std::process::id());
        assert_eq!(left.filter(|file| file.file_name().to_string_lossy().starts_with(&ours)).count(), 0, "no output is left behind");
    }

    #[test]
    fn a_command_that_hangs_ends_with_all_it_started() {
        let mut computer = Computer::new("hangs");
        computer.agents.limit = Duration::from_secs(2);
        computer.install("bin", "claude", StandIn { add: HANG, ..CLAUDE });
        let start = Instant::now();
        assert!(matches!(problem(computer.agents.connect(Agent::ClaudeCode)), Problem::Timeout { .. }));
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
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
        computer.agents.limit = Duration::from_secs(1);
        assert_eq!(computer.agents.program_of(Agent::Codex), None);
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    }

    #[test]
    fn cursor_gets_a_link_and_loses_only_our_entry() {
        let computer = Computer::new("cursor");
        let agents = &computer.agents;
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
