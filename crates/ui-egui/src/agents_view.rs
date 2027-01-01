//! The agents on this computer, each with a button that connects it to ShotCraft. For a page in Settings and any other
//! window that offers it.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use egui::{Button, Color32, Response, RichText, Role, Ui, WidgetInfo};

use shotcraft_engine::agents::{Agent, Agents, Connection};
use shotcraft_engine::{Error, Result};

use crate::settings_view::{Rows, done, group, info};
use crate::{platform, theme};

type Found = Vec<(Agent, Result<Connection>)>;
/// The connection after a change, and why the change failed.
type Changed = (Result<Connection>, Option<Error>);

/// The list. It works on threads of its own, and starts when it is first shown. A window with the list calls `finish`
/// once it is closed.
#[derive(Default)]
pub(crate) struct AgentList {
    agents: Option<Arc<Agents>>,
    /// `None` until the first look is over.
    rows: Option<Vec<Row>>,
    looking: Option<JoinHandle<Found>>,
    /// Look again as soon as no look or change is under way.
    look_again: bool,
    /// The last frame that showed the list in a window in use.
    seen: Option<u64>,
    /// What became of the click on Copy Setup.
    copied: Option<Result<(), String>>,
}

struct Row {
    agent: Agent,
    /// The connection, or why it is not known.
    now: Result<Connection, String>,
    work: Option<(Change, JoinHandle<Changed>)>,
    /// It has changed since the last look started, which may have seen it as it was before.
    changed: bool,
    /// Why the last change failed.
    problem: Option<String>,
    /// What the user has to do after connecting.
    next: Option<&'static str>,
    /// The user has read that on another page.
    told: bool,
}

/// All agents at once, for a window that connects them in one step.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Together {
    /// "Claude Code and Codex"
    pub names: String,
    pub state: State,
    /// Some have been connected from this window, and need a new session.
    pub new: bool,
    /// The user does not know this yet of all of them.
    pub untold: bool,
    /// Cursor waits for the user's answer.
    pub asks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// There is one to connect, or to ask again.
    Ready,
    Connecting,
    Connected,
    /// Not with all of them.
    Failed,
}

impl Together {
    /// `None` without agents. One that the user has turned off stays out of it.
    fn of(rows: &[Row]) -> Option<Self> {
        let rows: Vec<_> = rows.iter().filter(|row| row.now != Ok(Connection::Off)).collect();
        let names: Vec<_> = rows.iter().map(|row| row.agent.name()).collect();
        let (last, others) = names.split_last()?;
        let any = |is: fn(&Row) -> bool| rows.iter().any(|row| is(row));
        let state = if any(|row| row.work.is_some()) {
            State::Connecting
        } else if any(|row| row.is_free() && row.problem.is_none() && row.next.is_none()) {
            State::Ready
        } else if any(|row| row.problem.is_some() || row.now.is_err()) {
            State::Failed
        } else if any(Row::is_free) {
            State::Ready // Cursor has not got an answer.
        } else {
            State::Connected
        };
        Some(Self {
            names: if others.is_empty() { (*last).to_owned() } else { format!("{} and {last}", others.join(", ")) },
            state,
            new: any(|row| row.next.is_some() && !row.is_free()),
            untold: any(|row| row.next.is_some() && !row.is_free() && !row.told),
            asks: any(|row| row.next.is_some() && row.is_free()),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Connect,
    Disconnect,
}

enum Click {
    Change(Change),
    LookAgain,
}

impl Row {
    fn new(agent: Agent) -> Self {
        Self { agent, now: Ok(Connection::None), work: None, changed: false, problem: None, next: None, told: false }
    }

    /// Not connected, in no form.
    fn is_free(&self) -> bool {
        self.now == Ok(Connection::None) && self.work.is_none()
    }

    fn start(&mut self, agents: &Arc<Agents>, change: Change) {
        let (agents, agent) = (agents.clone(), self.agent);
        let work = move || {
            let result = if change == Change::Connect { agents.connect(agent) } else { agents.disconnect(agent) };
            match result {
                Ok(now) => (Ok(now), None),
                // Part of it may be done.
                Err(e) => (agents.connection(agent), Some(e)),
            }
        };
        (self.problem, self.next, self.changed, self.told) = (None, None, true, false);
        self.work = Some((change, std::thread::spawn(work)));
    }

    /// Takes over the result of a change that is done.
    fn finish(&mut self) {
        let Some((change, work)) = self.work.take_if(|(_, work)| work.is_finished()) else { return };
        let Ok((now, problem)) = work.join() else {
            self.problem = Some("ShotCraft made a mistake. Try again.".into());
            return;
        };
        self.now = now.map_err(|e| e.to_string());
        self.next = (change == Change::Connect && problem.is_none()).then_some(match self.agent {
            Agent::ClaudeCode => "Start a new session in Claude Code to use it",
            Agent::Codex => "Start a new session in Codex to use it",
            Agent::Cursor => "Cursor asks you to confirm it",
        });
        if self.agent == Agent::Cursor && self.now == Ok(Connection::ThisCopy) {
            self.next = None; // It asks only before it adds something.
        }
        self.problem = problem.map(|e| e.to_string());
    }

    fn show(&self, rows: &mut Rows<'_>, looking: bool) -> Option<Click> {
        let name = self.agent.name();
        let other = match &self.now {
            Ok(Connection::Other(other)) => Some(format!("Connected with another path: {other}")),
            Ok(Connection::Off) => Some(format!("Turned off in {name}")),
            _ => None,
        };
        // The name of the app itself has changed.
        let known_as = (self.agent == Agent::Cursor).then_some("Now called Grok Build");
        let click = rows.row(name, self.next.or(other.as_deref()).or(known_as), |ui| {
            if let Some((change, _)) = self.work {
                ui.label(if change == Change::Connect { "Connecting…" } else { "Disconnecting…" });
                ui.spinner();
                return None;
            }
            match &self.now {
                Err(_) => named(ui.add_enabled(!looking, Button::new("Try Again")), &format!("Try {name} again")).then_some(Click::LookAgain),
                Ok(Connection::None) => named(ui.add(primary("Connect")), &format!("Connect {name}")).then_some(Click::Change(Change::Connect)),
                Ok(now) => {
                    let connect = match now {
                        Connection::ThisCopy => {
                            done(ui, "Connected");
                            false
                        }
                        Connection::Other(_) => named(ui.button("Use This Copy"), &format!("Connect {name} to this copy")),
                        _ => named(ui.add(primary("Connect")), &format!("Connect {name}")),
                    };
                    let weak = RichText::new("Disconnect").size(12.0).color(ui.visuals().weak_text_color());
                    let disconnect = named(ui.add(Button::new(weak).frame_when_inactive(false)), &format!("Disconnect {name}"));
                    connect.then_some(Change::Connect).or(disconnect.then_some(Change::Disconnect)).map(Click::Change)
                }
            }
        });
        if let Some(problem) = self.problem.as_ref().or(self.now.as_ref().err()) {
            rows.detail(problem);
        }
        click
    }
}

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).color(Color32::WHITE)).fill(theme::ACCENT)
}

/// Whether a button was clicked, which screen readers tell from the same button in other rows.
fn named(button: Response, name: &str) -> bool {
    button.widget_info(|| WidgetInfo::labeled(Role::Button, button.enabled(), name));
    button.clicked()
}

impl AgentList {
    fn look(&mut self) {
        // New ones each time: the user may have installed an agent since.
        let agents = Arc::new(Agents::here());
        self.agents = Some(agents.clone());
        self.look_again = false;
        self.rows.iter_mut().flatten().for_each(|row| row.changed = false);
        self.looking = Some(std::thread::spawn(move || agents.find()));
    }

    /// Takes over what the threads have found, and looks again when the user comes back to the list: the agents have
    /// lists of their own, where this can change too.
    fn follow(&mut self, ctx: &egui::Context) {
        if let Some(looking) = self.looking.take_if(|looking| looking.is_finished()) {
            let mut before = self.rows.take().unwrap_or_default();
            let mut rows: Vec<Row> = Vec::new();
            for (agent, now) in looking.join().unwrap_or_default() {
                let mut row = before.iter().position(|row| row.agent == agent).map_or_else(|| Row::new(agent), |at| before.swap_remove(at));
                // The change knows better.
                if !row.changed {
                    let now = now.map_err(|e| e.to_string());
                    if now != row.now {
                        (row.problem, row.next) = (None, None);
                    }
                    row.now = now;
                }
                rows.push(row);
            }
            rows.extend(before.into_iter().filter(|row| row.work.is_some()));
            self.rows = Some(rows);
        }
        for row in self.rows.iter_mut().flatten() {
            row.finish();
        }
        let frame = ctx.cumulative_frame_nr();
        self.look_again |= ctx.input(|i| i.focused) && self.seen.replace(frame).is_none_or(|last| last + 1 < frame);
        let changing = self.rows.iter().flatten().any(|row| row.work.is_some());
        if (self.look_again || self.rows.is_none()) && self.looking.is_none() && !changing {
            self.look();
        }
        if self.looking.is_some() || changing {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// `None` until the first look is over, and on a computer without agents.
    pub(crate) fn together(&mut self, ctx: &egui::Context) -> Option<Together> {
        self.follow(ctx);
        Together::of(self.rows.as_ref()?)
    }

    /// The user has read what comes next for all that are connected.
    pub(crate) fn tell(&mut self) {
        self.rows.iter_mut().flatten().for_each(|row| row.told = true);
    }

    /// Connects every agent that does not have ShotCraft yet, in whatever form.
    pub(crate) fn connect_all(&mut self) {
        let Some(agents) = &self.agents else { return };
        self.rows.iter_mut().flatten().filter(|row| row.is_free()).for_each(|row| row.start(agents, Change::Connect));
    }

    /// Waits for the changes that are under way, which would otherwise end halfway with this process. They have a time limit.
    pub(crate) fn finish(&mut self) {
        let changes: Vec<_> = self.rows.iter_mut().flatten().filter_map(|row| row.work.take()).collect();
        if !changes.is_empty() {
            platform::let_window_go();
        }
        for (_, work) in changes {
            let _ = work.join();
        }
    }

    pub(crate) fn show(&mut self, ui: &mut Ui) {
        self.follow(ui.ctx());
        let looking = self.looking.is_some();
        let mut copy = false;
        group(ui, "", |rows| {
            match (&mut self.rows, &self.agents) {
                (Some(list), Some(agents)) => {
                    for row in list {
                        match row.show(rows, looking) {
                            Some(Click::Change(change)) => row.start(agents, change),
                            Some(Click::LookAgain) => self.look_again = true,
                            None => {}
                        }
                    }
                }
                _ => rows.row("Looking for your agents…", None, |ui| drop(ui.spinner())),
            }
            let help = if self.copied == Some(Ok(())) {
                "Copied. Paste it where your agent lists its MCP servers."
            } else {
                "For any other agent that uses MCP servers"
            };
            copy = rows.row("Another agent", Some(help), |ui| ui.button("Copy Setup").clicked());
            if let Some(Err(problem)) = &self.copied {
                rows.detail(problem);
            }
        });
        if let Some(agents) = self.agents.as_ref().filter(|_| copy) {
            self.copied = Some(agents.setup().map(|setup| ui.ctx().copy_text(setup)).map_err(|e| e.to_string()));
        }
        if cfg!(target_os = "macos") {
            info(ui, "The app your agent runs in, such as Terminal, needs the Screen Recording permission.");
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Instant;

    use egui::vec2;
    use shotcraft_engine::config::run_dir;

    use super::*;
    use crate::test_window::Window;

    #[derive(Default)]
    struct Page(AgentList);

    impl eframe::App for Page {
        fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
            self.0.show(ui);
        }
    }

    /// The home of a scratch run, where the agents keep their settings too.
    fn home() -> PathBuf {
        run_dir().parent().unwrap().to_owned()
    }

    /// Stands in for Claude Code. `add` waits while there is a file `hold`, and fails if there is one named `fail`.
    const CLAUDE: &str = r#"#!/bin/sh
list="$CLAUDE_CONFIG_DIR/.claude.json"
case "$2" in
add)
  while [ -f "$SHOTCRAFT_HOME/hold" ]; do sleep 0.05; done
  [ -f "$SHOTCRAFT_HOME/fail" ] && { echo "the disk is full" >&2; exit 1; }
  printf '{"mcpServers": {"shotcraft": {"command": "%s", "args": ["mcp"]}}}' "$7" > "$list" ;;
add-json) printf '{"mcpServers": {"shotcraft": %s}}' "$6" > "$list" ;;
remove) echo '{}' > "$list" ;;
esac
"#;

    /// Stands in for Codex, with its answer in the file `codex`. It counts the questions in `asked`, and waits while
    /// there is a file `wait`.
    const CODEX: &str = r#"#!/bin/sh
cd "$SHOTCRAFT_HOME"
case "$2" in
get)
  echo >> asked
  while [ -f wait ]; do sleep 0.05; done
  [ -f codex ] && exec cat codex
  echo "Error: No MCP server named 'shotcraft' found." >&2; exit 1 ;;
add) printf '{"transport": {"command": "%s", "args": ["mcp"]}}' "$5" > codex ;;
remove) rm codex ;;
esac
"#;

    /// The list, with both in place and this in its settings.
    fn window(test: &str, settings: &str) -> Option<Window<Page>> {
        let window = Window::open(module_path!(), test, vec2(560.0, 400.0), Page::default)?;
        install(settings);
        Some(window)
    }

    /// Puts both in place, with this in the settings of Claude Code.
    pub(crate) fn install(settings: &str) {
        let (bin, claude) = (home().join(".local").join("bin"), home().join(".claude"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join(".claude.json"), settings).unwrap();
        for (name, script) in [("claude", CLAUDE), ("codex", CODEX)] {
            std::fs::write(bin.join(name), script).unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Waits until the window shows a text, or no longer does.
    fn wait<A: eframe::App>(window: &mut Window<A>, text: &str, there: bool) {
        let end = Instant::now() + Duration::from_secs(8);
        while window.shows(text) != there {
            assert!(Instant::now() < end, "{text}, wanted {there}: {:?}", window.frame(&[]));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn wait_for<A: eframe::App>(window: &mut Window<A>, text: &str) {
        wait(window, text, true);
    }

    fn texts(window: &mut Window<Page>) -> Vec<String> {
        window.frame(&[]).into_iter().map(|(text, _)| text).collect()
    }

    #[test]
    fn a_click_connects_and_another_one_undoes_it() {
        let Some(mut window) = window("a_click_connects_and_another_one_undoes_it", "{}") else { return };
        assert!(window.shows("Looking for your agents…"));
        wait_for(&mut window, "Claude Code");
        assert!(!window.shows("Looking for your agents…") && !window.shows("Cursor"), "a scratch run leaves Cursor alone");
        assert!(window.spoken().contains(&"Connect Claude Code".to_owned()));

        std::fs::write(home().join("hold"), "").unwrap();
        window.click("Connect");
        assert!(window.shows("Connecting…"));
        std::fs::remove_file(home().join("hold")).unwrap();
        wait_for(&mut window, "Connected");
        assert!(window.shows("Start a new session in Claude Code to use it"));

        window.click("Disconnect");
        wait(&mut window, "Disconnecting…", false);
        assert!(
            window.spoken().contains(&"Connect Claude Code".to_owned())
                && !window.shows("Connected")
                && !window.shows("Start a new session in Claude Code to use it")
        );
    }

    #[test]
    fn a_failure_shows_in_the_row_until_the_next_try() {
        let Some(mut window) = window("a_failure_shows_in_the_row_until_the_next_try", "{}") else { return };
        std::fs::write(home().join("fail"), "").unwrap();
        wait_for(&mut window, "Connect");
        window.click("Connect");
        wait_for(&mut window, "Claude Code reported a problem. Solve it, then try again. It said: the disk is full");
        std::fs::remove_file(home().join("fail")).unwrap();
        window.click("Connect");
        wait_for(&mut window, "Connected");
        assert!(!texts(&mut window).iter().any(|text| text.contains("the disk is full")));
    }

    #[test]
    fn another_copy_gives_way_to_this_one() {
        let other = r#"{"mcpServers": {"shotcraft": {"command": "/old/shotcraft", "args": ["mcp"]}}}"#;
        let Some(mut window) = window("another_copy_gives_way_to_this_one", other) else { return };
        wait_for(&mut window, "Connected with another path: /old/shotcraft");
        assert!(!window.shows("Connected"));
        std::fs::write(home().join("fail"), "").unwrap();
        window.click("Use This Copy");
        wait_for(&mut window, "Claude Code reported a problem. Solve it, then try again. It said: the disk is full");
        assert!(window.shows("Connected with another path: /old/shotcraft"), "the other copy stays");
        std::fs::remove_file(home().join("fail")).unwrap();
        window.click("Use This Copy");
        wait_for(&mut window, "Connected");
        assert!(!window.shows("Connected with another path: /old/shotcraft"));
    }

    #[test]
    fn settings_that_cannot_be_read_can_be_tried_again() {
        let Some(mut window) = window("settings_that_cannot_be_read_can_be_tried_again", "{") else { return };
        wait_for(&mut window, "Try Again");
        assert!(texts(&mut window).iter().any(|text| text.contains(".claude.json cannot be read")));
        std::fs::write(home().join(".claude").join(".claude.json"), "{}").unwrap();
        window.click("Try Again");
        wait(&mut window, "Try Again", false);
        assert!(window.spoken().contains(&"Connect Claude Code".to_owned()));
        assert!(!texts(&mut window).iter().any(|text| text.contains("cannot be read")));
    }

    /// Waits until Codex was asked this often.
    fn asked(window: &mut Window<Page>, times: usize) {
        let end = Instant::now() + Duration::from_secs(8);
        while std::fs::read_to_string(home().join("asked")).unwrap_or_default().lines().count() < times {
            assert!(Instant::now() < end, "Codex was not asked");
            window.frame(&[]);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_look_from_before_a_change_does_not_undo_it() {
        let Some(mut window) = window("a_look_from_before_a_change_does_not_undo_it", "{}") else { return };
        wait_for(&mut window, "Connect");
        std::fs::write(home().join("wait"), "").unwrap();
        window.app.0.look_again = true;
        asked(&mut window, 2); // after Claude Code
        window.click("Connect");
        wait_for(&mut window, "Connected");
        assert!(window.app.0.looking.is_some());
        std::fs::remove_file(home().join("wait")).unwrap();
        wait(&mut window, "Connecting…", false);
        let end = Instant::now() + Duration::from_secs(8);
        while window.app.0.looking.is_some() {
            assert!(Instant::now() < end);
            window.frame(&[]);
        }
        assert!(window.shows("Connected") && window.shows("Start a new session in Claude Code to use it"));
    }

    #[test]
    fn one_look_at_a_time() {
        let Some(mut window) = window("one_look_at_a_time", "{") else { return };
        wait_for(&mut window, "Try Again");
        window.frame(&[]);
        assert!(window.app.0.looking.is_none(), "one is enough to open the page");
        std::fs::write(home().join("wait"), "").unwrap();
        window.click("Try Again");
        asked(&mut window, 2);
        window.click("Try Again");
        assert!(!window.app.0.look_again, "it is off while a look is under way");
        std::fs::remove_file(home().join("wait")).unwrap();
    }

    #[test]
    fn what_is_turned_off_in_codex_can_go() {
        let Some(mut window) = window("what_is_turned_off_in_codex_can_go", "{}") else { return };
        std::fs::write(home().join("codex"), r#"{"enabled": false, "transport": {"command": "/old/shotcraft", "args": ["mcp"]}}"#).unwrap();
        wait_for(&mut window, "Turned off in Codex");
        assert!(window.spoken().contains(&"Connect Codex".to_owned()) && !window.shows("Connected"));
        window.click("Disconnect");
        wait(&mut window, "Turned off in Codex", false);
        wait(&mut window, "Disconnecting…", false);
        assert!(!home().join("codex").exists());
    }

    #[test]
    fn all_agents_together() {
        let row = |agent, now| Row { now, ..Row::new(agent) };
        let (free, off, unreadable) = (|| Ok(Connection::None), || Ok(Connection::Off), || Err("cannot be read".to_owned()));
        let connected = |agent| Row { next: Some("Start a new session"), ..row(agent, Ok(Connection::ThisCopy)) };
        let asks = || Row { next: Some("Cursor asks"), ..Row::new(Agent::Cursor) };
        let failed = |agent| Row { problem: Some("the disk is full".into()), ..Row::new(agent) };
        let together = |names: &str, state, new, asks| Some(Together { names: names.into(), state, new, untold: new, asks });

        assert_eq!(Together::of(&[]), None);
        assert_eq!(Together::of(&[row(Agent::Codex, off())]), None, "the user has turned it off");
        assert_eq!(Together::of(&[row(Agent::ClaudeCode, free()), row(Agent::Codex, off())]), together("Claude Code", State::Ready, false, false));
        let both = "Claude Code and Codex";
        assert_eq!(Together::of(&[row(Agent::ClaudeCode, free()), row(Agent::Codex, unreadable())]), together(both, State::Ready, false, false));
        assert_eq!(Together::of(&[connected(Agent::ClaudeCode), row(Agent::Codex, unreadable())]), together(both, State::Failed, true, false));
        assert_eq!(Together::of(&[failed(Agent::ClaudeCode), connected(Agent::Codex)]), together(both, State::Failed, true, false));
        assert_eq!(Together::of(&[asks()]), together("Cursor", State::Ready, false, true), "it can ask again");
        assert_eq!(Together::of(&[connected(Agent::ClaudeCode), asks()]), together("Claude Code and Cursor", State::Ready, true, true));
        assert_eq!(Together::of(&[failed(Agent::ClaudeCode), asks()]), together("Claude Code and Cursor", State::Failed, false, true));
        let other = row(Agent::ClaudeCode, Ok(Connection::Other("/old/shotcraft".into())));
        assert_eq!(
            Together::of(&[other, connected(Agent::Codex), Row::new(Agent::Cursor)]),
            together("Claude Code, Codex and Cursor", State::Ready, true, false)
        );
        assert_eq!(Together::of(&[row(Agent::ClaudeCode, Ok(Connection::ThisCopy))]), together("Claude Code", State::Connected, false, false));
    }

    #[test]
    fn what_comes_next_is_told_once_for_each_connection() {
        let connected = |agent| Row { now: Ok(Connection::ThisCopy), next: Some("Start a new session"), ..Row::new(agent) };
        let mut list = AgentList { rows: Some(vec![connected(Agent::ClaudeCode)]), ..AgentList::default() };
        let untold = |list: &AgentList| Together::of(list.rows.as_ref().unwrap()).unwrap().untold;
        assert!(untold(&list));
        list.tell();
        let rows = list.rows.as_mut().unwrap();
        rows.push(Row::new(Agent::Codex));
        assert_eq!(Together::of(rows).unwrap().state, State::Ready);
        rows.pop();
        assert!(!untold(&list), "one that came and went changes nothing");
        list.rows.as_mut().unwrap().push(connected(Agent::Codex));
        assert!(untold(&list), "another one is connected");
    }

    #[test]
    fn a_closed_window_completes_its_change() {
        let Some(mut window) = window("a_closed_window_completes_its_change", "{}") else { return };
        wait_for(&mut window, "Connect");
        std::fs::write(home().join("hold"), "").unwrap();
        window.click("Connect");
        let release = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::remove_file(home().join("hold")).unwrap();
        });
        window.app.0.finish();
        release.join().unwrap();
        assert!(std::fs::read_to_string(home().join(".claude").join(".claude.json")).unwrap().contains("mcpServers"));
    }

    #[test]
    fn the_setup_for_another_agent_is_copied() {
        let Some(mut window) = window("the_setup_for_another_agent_is_copied", "{}") else { return };
        window.click("Copy Setup");
        assert!(window.shows("Copied. Paste it where your agent lists its MCP servers."));
    }
}
