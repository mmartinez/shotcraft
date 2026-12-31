//! The agents on this computer, each with a button that connects it to ShotCraft. For a page in Settings and any other
//! window that offers it.

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use egui::{Button, Color32, Response, RichText, Role, Ui, WidgetInfo};

use shotcraft_engine::agents::{Agent, Agents, Connection};
use shotcraft_engine::{Error, Result};

use crate::settings_view::{Rows, done, group, info};
use crate::theme;

type Found = Vec<(Agent, Result<Connection>)>;
/// The connection after a change, and why the change failed.
type Changed = (Result<Connection>, Option<Error>);

/// The list. It works on threads of its own, and starts when it is first shown.
#[derive(Default)]
pub(crate) struct AgentList {
    agents: Option<Arc<Agents>>,
    /// `None` until the first look is over.
    rows: Option<Vec<Row>>,
    looking: Option<JoinHandle<Found>>,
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
    /// Why the last change failed.
    problem: Option<String>,
    /// What the user has to do after connecting.
    next: Option<&'static str>,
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
        Self { agent, now: Ok(Connection::None), work: None, problem: None, next: None }
    }

    fn start(&mut self, agents: &Arc<Agents>, change: Change) {
        let (agents, agent) = (agents.clone(), self.agent);
        let work = move || {
            let result = if change == Change::Connect { agents.connect(agent) } else { agents.disconnect(agent) };
            match result {
                Ok(now) => (Ok(now), None),
                // Part of it may be done: another copy goes before this one comes.
                Err(e) => (agents.connection(agent), Some(e)),
            }
        };
        (self.problem, self.next) = (None, None);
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
        self.problem = problem.map(|e| e.to_string());
    }

    fn show(&self, rows: &mut Rows<'_>) -> Option<Click> {
        let name = self.agent.name();
        let other = match &self.now {
            Ok(Connection::Other(other)) => Some(format!("Connected with another path: {other}")),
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
                Err(_) => named(ui.button("Try Again"), &format!("Try {name} again")).then_some(Click::LookAgain),
                Ok(Connection::None) => named(ui.add(primary("Connect")), &format!("Connect {name}")).then_some(Click::Change(Change::Connect)),
                Ok(now) => {
                    let connect = if *now == Connection::ThisCopy {
                        done(ui, "Connected");
                        false
                    } else {
                        named(ui.button("Use This Copy"), &format!("Connect {name} to this copy"))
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
        let agents = self.agents.get_or_insert_with(|| Arc::new(Agents::here())).clone();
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
                // A change that is under way knows better.
                if row.work.is_none() {
                    let now = now.map_err(|e| e.to_string());
                    if now != row.now {
                        (row.problem, row.next) = (None, None);
                    }
                    row.now = now;
                }
                rows.push(row);
            }
            self.rows = Some(rows);
        }
        for row in self.rows.iter_mut().flatten() {
            row.finish();
        }
        let frame = ctx.cumulative_frame_nr();
        let back = ctx.input(|i| i.focused) && self.seen.replace(frame).is_none_or(|last| last + 1 < frame);
        if self.looking.is_none() && (back || self.rows.is_none()) {
            self.look();
        }
        if self.looking.is_some() || self.rows.iter().flatten().any(|row| row.work.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    pub(crate) fn show(&mut self, ui: &mut Ui) {
        self.follow(ui.ctx());
        let mut look = false;
        let mut copy = false;
        group(ui, "", |rows| {
            match (&mut self.rows, &self.agents) {
                (Some(list), Some(agents)) => {
                    for row in list {
                        match row.show(rows) {
                            Some(Click::Change(change)) => row.start(agents, change),
                            Some(Click::LookAgain) => look = true,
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
        if look {
            self.look();
        }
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
mod tests {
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
remove) echo '{}' > "$list" ;;
esac
"#;

    /// The list, with Claude Code in place and this in its settings.
    fn window(test: &str, settings: &str) -> Option<Window<Page>> {
        let window = Window::open(module_path!(), test, vec2(560.0, 400.0), Page::default)?;
        let (bin, claude) = (home().join(".local").join("bin"), home().join(".claude"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join(".claude.json"), settings).unwrap();
        std::fs::write(bin.join("claude"), CLAUDE).unwrap();
        std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        Some(window)
    }

    /// Waits until the window shows a text, or no longer does.
    fn wait(window: &mut Window<Page>, text: &str, there: bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while window.shows(text) != there {
            assert!(Instant::now() < end, "{text}, wanted {there}: {:?}", window.frame(&[]));
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for(window: &mut Window<Page>, text: &str) {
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
        assert!(window.shows("Connect") && !window.shows("Connected") && !window.shows("Start a new session in Claude Code to use it"));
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
        assert!(!window.shows("Use This Copy"), "the other copy is gone already");
        std::fs::remove_file(home().join("fail")).unwrap();
        window.click("Connect");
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
        assert!(window.shows("Connect"));
        assert!(!texts(&mut window).iter().any(|text| text.contains("cannot be read")));
    }

    #[test]
    fn the_setup_for_another_agent_is_copied() {
        let Some(mut window) = window("the_setup_for_another_agent_is_copied", "{}") else { return };
        window.click("Copy Setup");
        assert!(window.shows("Copied. Paste it where your agent lists its MCP servers."));
    }
}
