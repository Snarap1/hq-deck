//! Sending comments to the coding agent through herdr-core (`hc`) or the older herdr.
//!
//! The agent is a live terminal on this machine whose program is known to be an agent (under
//! `hc`, it reports status over OSC 7501; under herdr, `agent list` names it) and whose working
//! directory is this worktree or inside it. `hc send` pastes the text and presses Enter; it
//! refuses a blocked agent, so a send never answers someone's permission dialog. herdr has no
//! such refusal, so the status is checked here, and the text is pasted without Enter and the
//! agent focused for the reviewer to submit. Several agents in the worktree are not a refusal:
//! [`Agent::choices`] lists them, the picker lets the reviewer name one, and
//! [`Agent::pinned`] sends to it by address. The parses and the pick are pure; `Agent` runs the
//! subprocesses.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::export::ExportTarget;

/// One row of `hc ls --json`, only the fields the pick reads.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Terminal {
    pub address: String,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub state: Option<String>,
    /// Present only for a program that reports status: an agent.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// The viewer place, `workspace / tab`.
    #[serde(default)]
    #[serde(rename = "where")]
    pub place: Option<String>,
}

#[derive(Deserialize)]
struct Listing {
    #[serde(default)]
    terminals: Vec<Terminal>,
}

/// Parse `hc ls --json`.
pub fn parse_listing(json: &str) -> Result<Vec<Terminal>> {
    Ok(serde_json::from_str::<Listing>(json).context("parsing hc ls --json")?.terminals)
}

/// One entry of `herdr agent list`, only the fields the pick reads.
#[derive(Deserialize)]
struct HerdrAgent {
    pane_id: String,
    tab_id: String,
    agent_status: String,
    agent: Option<String>,
    name: Option<String>,
    display_agent: Option<String>,
    /// The live directory; `cwd` can stay at the pane's launch directory.
    foreground_cwd: Option<PathBuf>,
    cwd: Option<PathBuf>,
}

#[derive(Deserialize)]
struct HerdrResponse {
    result: HerdrAgents,
}

#[derive(Deserialize)]
struct HerdrAgents {
    agents: Vec<HerdrAgent>,
}

/// Parse `herdr agent list` into the rows the pick reads, with the tab id as the place.
pub fn parse_herdr_listing(json: &str) -> Result<Vec<Terminal>> {
    let response: HerdrResponse = serde_json::from_str(json).context("parsing herdr agent list")?;
    Ok(response
        .result
        .agents
        .into_iter()
        .filter(|agent| agent.agent.is_some())
        .map(|agent| Terminal {
            address: agent.pane_id,
            cwd: agent.foreground_cwd.or(agent.cwd),
            state: None,
            status: Some(agent.agent_status),
            name: [agent.name, agent.display_agent, agent.agent]
                .into_iter()
                .flatten()
                .find(|name| !name.is_empty()),
            place: Some(agent.tab_id),
        })
        .collect())
}

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// `text` as one bracketed paste, so a vim-style input in normal mode inserts it instead of
/// running it. The body is rebuilt with a suffix check per character, so a terminator never
/// survives, not even one spliced together by an earlier removal.
fn pasted(text: &str) -> String {
    let mut body = String::with_capacity(text.len());
    for ch in text.chars() {
        body.push(ch);
        if body.ends_with(PASTE_END) {
            body.truncate(body.len() - PASTE_END.len());
        }
    }
    format!("{PASTE_START}{body}{PASTE_END}")
}

impl Terminal {
    /// How the status line names it: its name, else its address.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.address)
    }
}

/// One agent a send can go to, as the picker lists it: the address that receives, the name the
/// status line uses, the place that tells two same-named agents apart, and the last reported
/// status (`blocked` refuses the send up front).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub address: String,
    pub label: String,
    /// The viewer place, `workspace / tab`.
    pub place: Option<String>,
    pub status: Option<String>,
}

impl Choice {
    fn of(terminal: &Terminal) -> Self {
        Self {
            address: terminal.address.clone(),
            label: terminal.label().to_string(),
            place: terminal.place.clone(),
            status: terminal.status.clone(),
        }
    }
}

/// The agents a send could go to here, for the picker: the one in hq-deck's own tab first,
/// since that is the one the auto-pick would have taken, then by name. Two agents in the
/// worktree is no longer a refusal: the reviewer names the recipient.
pub fn choice_rows(terminals: &[Terminal], repo: &Path, own: Option<&str>) -> Vec<Choice> {
    let place = own_place(terminals, own);
    let mut choices: Vec<Choice> =
        live_candidates(terminals, repo, own).into_iter().map(Choice::of).collect();
    choices.sort_by_key(|c| (place.is_none() || c.place.as_deref() != place, c.label.clone()));
    choices
}

/// Why no single agent was picked.
#[derive(Debug, PartialEq, Eq)]
pub enum PickError {
    None,
    Ambiguous(Vec<String>),
}

/// The terminals a send could target: live, local (a `machine/t7` address is another machine's
/// path space), reporting status (which is what makes it an agent at all), not `own` (the
/// terminal hq-deck itself runs in), and working at or under `repo`.
fn live_candidates<'a>(
    terminals: &'a [Terminal],
    repo: &Path,
    own: Option<&str>,
) -> Vec<&'a Terminal> {
    terminals
        .iter()
        .filter(|t| t.state.as_deref().is_none_or(|s| s == "live"))
        .filter(|t| !t.address.contains('/'))
        .filter(|t| t.status.is_some())
        .filter(|t| Some(t.address.as_str()) != own)
        .filter(|t| t.cwd.as_deref().is_some_and(|cwd| cwd.starts_with(repo)))
        .collect()
}

/// The place hq-deck's own terminal sits in: the tab several candidates narrow to.
fn own_place<'a>(terminals: &'a [Terminal], own: Option<&str>) -> Option<&'a str> {
    own.and_then(|own| terminals.iter().find(|t| t.address == own)).and_then(|t| t.place.as_deref())
}

/// The agent for `repo`, from the candidates above. Several of them narrow to the ones in
/// hq-deck's own tab; still several is ambiguous, which `Agent::choices` turns into the picker.
pub fn pick<'a>(
    terminals: &'a [Terminal],
    repo: &Path,
    own: Option<&str>,
) -> Result<&'a Terminal, PickError> {
    let candidates = live_candidates(terminals, repo, own);
    match candidates.as_slice() {
        [] => Err(PickError::None),
        [one] => Ok(one),
        many => {
            let place = own_place(terminals, own);
            let here: Vec<&&Terminal> =
                many.iter().filter(|t| place.is_some() && t.place.as_deref() == place).collect();
            if let [one] = here.as_slice() {
                return Ok(one);
            }
            Err(PickError::Ambiguous(many.iter().map(|t| t.label().to_string()).collect()))
        }
    }
}

/// The addresses whose foreground cwd is worth fetching before giving up: they pass every
/// filter but the worktree one, so a stale reported cwd is the only thing keeping them out.
/// `hc ls` reports the pane's launch directory, which a shell that started an agent never
/// updates; the live program's own cwd is in `hc get`.
fn probe_candidates(terminals: &[Terminal], repo: &Path, own: Option<&str>) -> Vec<String> {
    terminals
        .iter()
        .filter(|t| t.state.as_deref().is_none_or(|s| s == "live"))
        .filter(|t| !t.address.contains('/'))
        .filter(|t| t.status.is_some())
        .filter(|t| Some(t.address.as_str()) != own)
        .filter(|t| t.cwd.as_deref().is_none_or(|cwd| !cwd.starts_with(repo)))
        .map(|t| t.address.clone())
        .collect()
}

/// The live program's cwd from `hc get <t> --json`; `None` when it reports none.
fn foreground_cwd(json: &str) -> Option<PathBuf> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    value.get("foreground")?.get("cwd")?.as_str().map(PathBuf::from)
}

/// A failed send, typed so the status line can say what to do.
#[derive(Debug)]
pub enum SendError {
    NoHc,
    NoAgent,
    Ambiguous(Vec<String>),
    Blocked(String),
    Failed { agent: String, detail: String },
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoHc => write!(f, "hc not found on PATH"),
            Self::NoAgent => write!(f, "no agent in this worktree"),
            Self::Ambiguous(names) => write!(f, "several agents: {}", names.join(", ")),
            Self::Blocked(agent) => write!(f, "{agent} is blocked"),
            Self::Failed { agent, detail } => write!(f, "send to {agent} failed: {detail}"),
        }
    }
}

impl std::error::Error for SendError {}

/// The `hc` error envelope: `{"error":{"kind":...,"message":...}}`.
fn error_kind(output: &str) -> Option<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(output.trim()).ok()?;
    let error = value.get("error")?;
    Some((
        error.get("kind")?.as_str()?.to_string(),
        error.get("message").and_then(|m| m.as_str()).unwrap_or_default().to_string(),
    ))
}

/// What hq-deck runs inside, which decides how it reaches the agent.
#[derive(Debug, PartialEq, Eq)]
pub enum Host {
    /// `hc`, with the terminal hq-deck runs in, if any: never a target.
    Hc { own: Option<String> },
    /// A herdr pane, with hq-deck's own pane (never a target) and tab.
    Herdr { pane: String, tab: Option<String> },
}

impl Host {
    /// An `hc` terminal wins over herdr's variables, which it may have inherited from the pane
    /// that started the core. Outside both, `hc` still works, so it is the default.
    fn resolve(
        hc_terminal: Option<String>,
        herdr_pane: Option<String>,
        herdr_tab: Option<String>,
    ) -> Self {
        match (hc_terminal, herdr_pane) {
            (Some(own), _) => Self::Hc { own: Some(own) },
            (None, Some(pane)) => Self::Herdr { pane, tab: herdr_tab },
            (None, None) => Self::Hc { own: None },
        }
    }

    fn from_env() -> Self {
        let var = |name| std::env::var(name).ok().filter(|s: &String| !s.is_empty());
        Self::resolve(var("HC_TERMINAL_ID"), var("HERDR_PANE_ID"), var("HERDR_TAB_ID"))
    }
}

/// The agent for the worktree at `repo`, reached through `host`.
#[derive(Debug)]
pub struct Agent {
    pub repo: PathBuf,
    pub host: Host,
    /// The agent a picker chose: sent to by address, never re-picked. `None` resolves the
    /// worktree's one agent on every send.
    pub target: Option<Choice>,
}

impl Agent {
    pub fn from_env(repo: &Path) -> Self {
        let repo = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        Self { repo, host: Host::from_env(), target: None }
    }

    /// The same send, aimed at a choice from [`Agent::choices`] rather than the auto-pick.
    #[must_use]
    pub fn pinned(self, choice: Option<Choice>) -> Self {
        Self { target: choice, ..self }
    }

    fn hc() -> std::process::Command {
        crate::proc::command("hc")
    }

    fn herdr() -> std::process::Command {
        crate::proc::command(std::env::var("HERDR_BIN_PATH").unwrap_or_else(|_| "herdr".into()))
    }

    /// hq-deck's own terminal, never a target. Under herdr it is the pane hq-deck runs in, which
    /// `list` adds to the agents it was given.
    fn own(&self) -> Option<&str> {
        match &self.host {
            Host::Hc { own } => own.as_deref(),
            Host::Herdr { pane, .. } => Some(pane),
        }
    }

    /// The agents a send could go to here, for the picker.
    pub fn choices(&self) -> Result<Vec<Choice>, SendError> {
        let terminals = self.list()?;
        Ok(choice_rows(&terminals, &self.repo, self.own()))
    }

    /// The host's terminal listing, with hq-deck's own pane added under herdr (whose list holds
    /// agents only) and, under `hc`, the live-cwd probe run when no agent reports a directory in
    /// this worktree.
    fn list(&self) -> Result<Vec<Terminal>, SendError> {
        match &self.host {
            Host::Hc { own } => {
                if !crate::proc::on_path("hc") {
                    return Err(SendError::NoHc);
                }
                let out = Self::hc()
                    .args(["ls", "--json"])
                    .output()
                    .map_err(|e| SendError::Failed { agent: "hc".into(), detail: e.to_string() })?;
                let listing = String::from_utf8_lossy(&out.stdout);
                let mut terminals = parse_listing(&listing).map_err(|e| SendError::Failed {
                    agent: "hc".into(),
                    detail: format!("{e:#}: {}", String::from_utf8_lossy(&out.stderr).trim()),
                })?;
                // `hc ls` reports the pane's launch directory, so an agent whose shell has not
                // moved hides behind a stale cwd; when nothing picks, its live program's cwd
                // decides instead.
                if live_candidates(&terminals, &self.repo, own.as_deref()).is_empty() {
                    for address in probe_candidates(&terminals, &self.repo, own.as_deref()) {
                        let Ok(out) = Self::hc().args(["get", "--json", &address]).output() else {
                            continue;
                        };
                        if let Some(cwd) = foreground_cwd(&String::from_utf8_lossy(&out.stdout))
                            && let Some(t) = terminals.iter_mut().find(|t| t.address == address)
                        {
                            t.cwd = Some(cwd);
                        }
                    }
                }
                Ok(terminals)
            }
            Host::Herdr { pane, tab } => {
                let failed = |detail: String| SendError::Failed { agent: "herdr".into(), detail };
                let out = Self::herdr()
                    .args(["agent", "list"])
                    .output()
                    .map_err(|e| failed(e.to_string()))?;
                let listing = String::from_utf8_lossy(&out.stdout);
                let mut terminals = parse_herdr_listing(&listing).map_err(|e| {
                    failed(format!("{e:#}: {}", String::from_utf8_lossy(&out.stderr).trim()))
                })?;
                // herdr lists agents only, and the pick finds hq-deck's own tab through its own
                // row.
                if !terminals.iter().any(|t| t.address == *pane) {
                    terminals.push(Terminal {
                        address: pane.clone(),
                        cwd: None,
                        state: None,
                        status: None,
                        name: None,
                        place: tab.clone(),
                    });
                }
                Ok(terminals)
            }
        }
    }

    fn send_to(&self, text: &str) -> Result<String, SendError> {
        // A picker's choice names the recipient outright, so nothing is listed again and an
        // agent opening in between cannot redirect the send.
        if let Some(choice) = &self.target {
            return self.send_choice(choice, text);
        }
        let terminals = self.list()?;
        let agent = match pick(&terminals, &self.repo, self.own()) {
            Ok(agent) => agent,
            Err(PickError::None) => return Err(SendError::NoAgent),
            Err(PickError::Ambiguous(names)) => return Err(SendError::Ambiguous(names)),
        };
        self.send_choice(&Choice::of(agent), text)
    }

    /// Send `text` to `choice` through the host's CLI, returning the name the status line shows.
    fn send_choice(&self, choice: &Choice, text: &str) -> Result<String, SendError> {
        match &self.host {
            Host::Hc { .. } => Self::send_through_hc(choice, text),
            Host::Herdr { .. } => Self::send_through_herdr(choice, text),
        }
    }

    fn send_through_herdr(choice: &Choice, text: &str) -> Result<String, SendError> {
        let failed = |detail: String| SendError::Failed { agent: choice.label.clone(), detail };
        if choice.status.as_deref() == Some("blocked") {
            return Err(SendError::Blocked(choice.label.clone()));
        }
        let out = Self::herdr()
            .args(["pane", "send-text", &choice.address, &pasted(text)])
            .output()
            .map_err(|e| failed(e.to_string()))?;
        if !out.status.success() {
            return Err(failed(String::from_utf8_lossy(&out.stderr).trim().to_string()));
        }
        // The text is delivered: a failed focus must not fail the export, or the comments stay
        // and the next send pastes them twice.
        let _ = Self::herdr().args(["agent", "focus", &choice.address]).output();
        Ok(choice.label.clone())
    }

    fn send_through_hc(choice: &Choice, text: &str) -> Result<String, SendError> {
        if !crate::proc::on_path("hc") {
            return Err(SendError::NoHc);
        }
        let failed = |detail: String| SendError::Failed { agent: choice.label.clone(), detail };
        let out = Self::hc()
            .args(["send", "--json", "--", &choice.address, text])
            .output()
            .map_err(|e| failed(e.to_string()))?;
        if out.status.success() {
            return Ok(choice.label.clone());
        }
        Err(send_refusal(
            choice.label.clone(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ))
    }
}

/// Why a failed `hc send` failed. `hc` writes its error envelope to stderr even under `--json`,
/// so that is where it is read; stdout is the fallback, should a version print it there. A
/// `blocked` refusal is its own error, so the status line tells the reviewer to answer the
/// agent rather than calling the send broken.
fn send_refusal(agent: String, stdout: &str, stderr: &str) -> SendError {
    match error_kind(stderr).or_else(|| error_kind(stdout)) {
        Some((kind, _)) if kind == "blocked" => SendError::Blocked(agent),
        Some((kind, message)) => SendError::Failed { agent, detail: format!("{kind}: {message}") },
        None => SendError::Failed { agent, detail: format!("{} {}", stdout.trim(), stderr.trim()) },
    }
}

impl ExportTarget for Agent {
    fn label(&self) -> &'static str {
        "agent"
    }

    fn success_message(&self, count: usize) -> String {
        let noun = if count == 1 { "comment" } else { "comments" };
        match self.host {
            Host::Hc { .. } => format!("sent {count} {noun} to the agent"),
            Host::Herdr { .. } => format!("pasted {count} {noun} into the agent"),
        }
    }

    fn failure_message(&self) -> String {
        "send failed".to_string()
    }

    fn failure_message_for(&self, err: &anyhow::Error) -> String {
        match err.downcast_ref::<SendError>() {
            Some(SendError::NoHc) => "hc not found - install herdr-core, or y to copy".into(),
            Some(SendError::NoAgent) => "no agent in this worktree - y to copy".into(),
            // The picker asks which agent, so this only reaches the status line from a send
            // that bypassed it (a direct `export` in a test, say).
            Some(SendError::Ambiguous(names)) => {
                format!("several agents here ({}) - move one to this tab", names.join(", "))
            }
            Some(SendError::Blocked(agent)) => format!("{agent} is blocked - answer it first"),
            Some(SendError::Failed { agent, .. }) => format!("send to {agent} failed"),
            None => self.failure_message(),
        }
    }

    fn export(&self, text: &str) -> Result<()> {
        match self.send_to(text) {
            Ok(agent) => {
                crate::logln!("sent to {agent}");
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Host, PickError, SendError, Terminal, choice_rows, error_kind, foreground_cwd,
        parse_herdr_listing, parse_listing, pasted, pick, probe_candidates, send_refusal,
    };
    use std::path::Path;

    const LISTING: &str = r#"{"hidden_finished":2,"terminals":[
        {"address":"t19","agent":"claude-code","cwd":"/w/app/sub","state":"live","status":"working","where":"app / 1"},
        {"address":"t1t","agent":"zsh","cwd":"/w/app","state":"live","turn":0,"where":"app / 1"},
        {"address":"t20","agent":"zsh","cwd":"/w/app","state":"live","where":"app / 1"},
        {"address":"t30","agent":"claude-code","cwd":"/w/other","state":"live","status":"idle","where":"x / 1"},
        {"address":"box/t3","agent":"claude-code","cwd":"/w/app","state":"live","status":"idle"}
    ]}"#;

    fn agent(address: &str, cwd: &str, place: &str) -> Terminal {
        Terminal {
            address: address.into(),
            cwd: Some(cwd.into()),
            state: Some("live".into()),
            status: Some("idle".into()),
            name: None,
            place: Some(place.into()),
        }
    }

    #[test]
    fn picks_the_one_status_reporting_local_terminal_under_the_worktree() {
        let terminals = parse_listing(LISTING).unwrap();
        let picked = pick(&terminals, Path::new("/w/app"), Some("t20")).unwrap();
        assert_eq!(
            picked.address, "t19",
            "shells, other trees, and other machines are not agents here"
        );
    }

    #[test]
    fn a_sibling_directory_with_a_shared_prefix_is_not_inside_the_worktree() {
        let terminals = vec![agent("t1", "/w/app-old", "a / 1")];
        assert_eq!(pick(&terminals, Path::new("/w/app"), None), Err(PickError::None));
    }

    #[test]
    fn never_targets_its_own_terminal_or_a_finished_one() {
        let mut done = agent("t2", "/w/app", "a / 1");
        done.state = Some("finished".into());
        let terminals = vec![agent("t1", "/w/app", "a / 1"), done];
        assert_eq!(pick(&terminals, Path::new("/w/app"), Some("t1")), Err(PickError::None));
    }

    #[test]
    fn several_agents_narrow_to_the_one_in_this_tab_else_are_ambiguous() {
        let mut own = agent("t0", "/w/app", "a / 2");
        own.status = None;
        let terminals = vec![own, agent("t1", "/w/app", "a / 1"), agent("t2", "/w/app", "a / 2")];
        assert_eq!(pick(&terminals, Path::new("/w/app"), Some("t0")).unwrap().address, "t2");
        assert_eq!(
            pick(&terminals, Path::new("/w/app"), None),
            Err(PickError::Ambiguous(vec!["t1".into(), "t2".into()]))
        );
    }

    #[test]
    fn the_picker_lists_the_worktrees_agents_this_tab_first() {
        let mut own = agent("t0", "/w/app", "app / 2");
        own.status = None;
        let mut else_tab = agent("t3", "/w/app", "other / 1");
        else_tab.name = Some("zed".into());
        let mut this_tab = agent("t1", "/w/app", "app / 2");
        this_tab.name = Some("alpha".into());
        this_tab.status = Some("blocked".into());
        let terminals = vec![own, agent("t9", "/w/other", "app / 1"), else_tab, this_tab];
        let rows = choice_rows(&terminals, Path::new("/w/app"), Some("t0"));
        assert_eq!(
            rows.iter().map(|c| (c.label.as_str(), c.place.as_deref())).collect::<Vec<_>>(),
            vec![("alpha", Some("app / 2")), ("zed", Some("other / 1"))],
            "the worktree's agents only, hq-deck's own tab first"
        );
        assert_eq!(rows[0].address, "t1", "the address is what the picker sends to");
        assert_eq!(
            rows[0].status.as_deref(),
            Some("blocked"),
            "the picker can warn before the choice is made"
        );
    }

    #[test]
    fn an_hc_terminal_wins_over_inherited_herdr_variables() {
        let hc = || Some("t1".to_string());
        let pane = || Some("w1:p1".to_string());
        let tab = || Some("w1:t1".to_string());
        assert_eq!(Host::resolve(hc(), pane(), tab()), Host::Hc { own: hc() });
        assert_eq!(
            Host::resolve(None, pane(), tab()),
            Host::Herdr { pane: "w1:p1".into(), tab: tab() }
        );
        assert_eq!(Host::resolve(None, None, None), Host::Hc { own: None });
    }

    const HERDR_LISTING: &str = r#"{"id":"cli:agent:list","result":{"type":"agent_list","agents":[
        {"agent":"claude","agent_status":"blocked","cwd":"/launch","foreground_cwd":"/w/app/sub",
         "pane_id":"w1:p1","tab_id":"w1:t1","workspace_id":"w1"},
        {"agent":"codex","name":"reviewer","agent_status":"idle","cwd":"/w/other",
         "pane_id":"w1:p2","tab_id":"w1:t2","workspace_id":"w1"},
        {"agent_status":"unknown","cwd":"/w/app","pane_id":"w1:p3","tab_id":"w1:t1",
         "workspace_id":"w1"}
    ]}}"#;

    /// The observed shape: an agent's shell stays at its launch directory, so `hc ls` reports
    /// a stale cwd; `hc get` has the live program's own one.
    const STALE_LISTING: &str = r#"{"hidden_finished":17,"terminals":[
        {"address":"t5g","agent":"zsh","cwd":"/w/other","state":"live","turn":19,"where":"other / 1"},
        {"address":"t63","agent":"omp","cwd":"/w/other","state":"live","status":"working","turn":0,"where":"app / 1"}
    ]}"#;

    const GET: &str = r#"{"address":"t63","argv":["/usr/bin/zsh"],"cols":150,"cwd":"/w/other",
        "foreground":{"argv":["omp"],"cwd":"/w/app/sub","name":"omp","pid":17067},
        "identity":"ghostty","state":"live","status":{"app":"omp","state":"working"}}"#;

    #[test]
    fn a_stale_reported_cwd_is_refined_from_the_live_program() {
        let terminals = parse_listing(STALE_LISTING).unwrap();
        assert_eq!(
            pick(&terminals, Path::new("/w/app"), Some("t5g")),
            Err(PickError::None),
            "the launch directory is not this worktree"
        );
        assert_eq!(
            probe_candidates(&terminals, Path::new("/w/app"), Some("t5g")),
            vec!["t63".to_string()],
            "the shell in another tree is not probed, the agent is"
        );
        assert_eq!(foreground_cwd(GET).as_deref(), Some(Path::new("/w/app/sub")));
        // What `send_through_hc` does with the answer: the live cwd replaces the stale one.
        let mut refined = terminals;
        refined[1].cwd = foreground_cwd(GET);
        assert_eq!(
            pick(&refined, Path::new("/w/app"), Some("t5g")).unwrap().address,
            "t63",
            "the agent works at or under the worktree after all"
        );
    }

    #[test]
    fn foreground_cwd_reads_only_the_live_program() {
        assert_eq!(
            foreground_cwd(r#"{"foreground":{"cwd":"/w/app"}}"#).as_deref(),
            Some(Path::new("/w/app"))
        );
        assert_eq!(foreground_cwd(r#"{"foreground":{}}"#), None);
        assert_eq!(foreground_cwd(r#"{"cwd":"/w/app"}"#), None);
        assert_eq!(foreground_cwd("not json"), None);
    }

    #[test]
    fn probes_only_candidates_kept_out_by_the_worktree_filter() {
        // cwd missing or outside counts; a cwd inside, a machine address, and the own
        // terminal do not. Anything status-reporting in another tree is probed: it may be an
        // agent hiding behind a stale launch directory.
        let mut inside = agent("t1", "/w/app/sub", "app / 1");
        inside.status = Some("working".into());
        let mut elsewhere = agent("t2", "/w/other", "x / 1");
        elsewhere.status = Some("working".into());
        let mut remote = agent("box/t3", "/w/other", "x / 1");
        remote.status = Some("working".into());
        let mut own = agent("t4", "/w/other", "x / 1");
        own.status = Some("working".into());
        let mut no_cwd = agent("t5", "/w/app", "app / 1");
        no_cwd.cwd = None;
        no_cwd.status = Some("working".into());
        assert_eq!(
            probe_candidates(
                &[inside, elsewhere, remote, own, no_cwd],
                Path::new("/w/app"),
                Some("t4")
            ),
            vec!["t2".to_string(), "t5".to_string()]
        );
    }

    #[test]
    fn a_herdr_listing_maps_onto_the_same_pick() {
        let terminals = parse_herdr_listing(HERDR_LISTING).unwrap();
        assert_eq!(terminals.len(), 2, "a pane without an agent is not an agent");
        assert_eq!(terminals[1].label(), "reviewer");
        let picked = pick(&terminals, Path::new("/w/app"), Some("w1:p9")).unwrap();
        assert_eq!(picked.address, "w1:p1", "the live directory decides, not the launch one");
        assert_eq!(picked.label(), "claude");
        assert_eq!(picked.status.as_deref(), Some("blocked"));
    }

    #[test]
    fn a_paste_cannot_be_ended_early_by_its_own_text() {
        assert_eq!(pasted("hi\nthere"), "\x1b[200~hi\nthere\x1b[201~");
        let spliced = "a\x1b[20\x1b[201~1~b";
        assert_eq!(pasted(spliced), "\x1b[200~ab\x1b[201~");
    }

    #[test]
    fn reads_the_hc_error_envelope() {
        let out = r#"{"error":{"hint":"h","kind":"blocked","message":"t1 is blocked"}}"#;
        assert_eq!(error_kind(out), Some(("blocked".into(), "t1 is blocked".into())));
        assert_eq!(error_kind("not json"), None);
    }

    #[test]
    fn a_blocked_refusal_on_stderr_reads_as_blocked() {
        // `hc send --json` prints its error envelope on stderr, with stdout empty.
        let stderr = r#"{"error":{"hint":"h","kind":"blocked","message":"t1 is blocked"}}"#;
        let err = send_refusal("step2".into(), "", stderr);
        assert!(matches!(&err, SendError::Blocked(a) if a == "step2"), "{err:?}");
        let other = r#"{"error":{"kind":"not_found","message":"no terminal \"t9\""}}"#;
        let err = send_refusal("step2".into(), "", other);
        assert!(
            matches!(&err, SendError::Failed { detail, .. } if detail.starts_with("not_found:")),
            "{err:?}"
        );
        // An envelope on stdout still reads, and noise on both streams is kept for the log.
        assert!(matches!(send_refusal("a".into(), stderr, ""), SendError::Blocked(_)));
        let err = send_refusal("a".into(), "out", "boom");
        assert!(
            matches!(&err, SendError::Failed { detail, .. } if detail == "out boom"),
            "{err:?}"
        );
    }
}
