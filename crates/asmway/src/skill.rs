//! `skill`: the skill for coding agents, in the repository or with `--user` in the home folder.

use crate::args::Args;
use asmway_core::skill::{self, AGENTS, Agent, FOLDERS, Folder, Scope, State};
use std::fmt::Write as _;
use std::path::PathBuf;

/// The skill of this version of the tool.
pub(crate) const SKILL: &str = include_str!("../../../skills/asmway/SKILL.md");
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the skill goes: the repository, or the home folder of the person.
struct Place {
    scope: Scope,
    /// The top of the repository, or the home folder.
    base: PathBuf,
    /// Claude Code's folder when it is set to another place.
    claude: Option<PathBuf>,
}

impl Place {
    fn project() -> Result<Self, String> {
        let here = std::env::current_dir().map_err(|e| format!("the current folder: {e}"))?;
        // `.git` is a file in a worktree.
        let root = here.ancestors().find(|folder| folder.join(".git").exists());
        Ok(Self {
            scope: Scope::Project,
            base: root.ok_or("this is not a git repository; for your home folder: --user")?.to_path_buf(),
            claude: None,
        })
    }

    fn user() -> Result<Self, String> {
        let base = std::env::home_dir().filter(|h| h.is_absolute()).ok_or("the home folder is not known")?;
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && *dir != base.join(".claude"));
        Ok(Self { scope: Scope::User { claude_moved: claude.is_some() }, base, claude })
    }

    fn path(&self, folder: Folder) -> PathBuf {
        match (&self.claude, folder) {
            // The folder that is set takes the place of `.claude`.
            (Some(dir), Folder::Claude) => dir.join(folder.file().trim_start_matches(".claude/")),
            _ => self.base.join(folder.file()),
        }
    }

    /// The path as it is printed.
    fn name(&self, folder: Folder) -> String {
        match (self.scope, &self.claude, folder) {
            (Scope::Project, ..) => folder.file().to_owned(),
            (_, Some(_), Folder::Claude) => self.path(folder).display().to_string(),
            _ => format!("~/{}", folder.file()),
        }
    }

    fn found(&self) -> Vec<Agent> {
        let there = |a: &Agent, sign: &str| {
            let moved = self.claude.as_ref().filter(|_| *a == Agent::Claude);
            moved.map_or_else(|| self.base.join(sign), Clone::clone).is_dir()
        };
        AGENTS.iter().copied().filter(|a| a.signs(self.scope).iter().any(|sign| there(a, sign))).collect()
    }

    /// The state of the skill in `folder`; none when it is not there.
    fn read(&self, folder: Folder) -> Result<Option<State>, String> {
        match std::fs::read(self.path(folder)) {
            Ok(bytes) => Ok(Some(skill::state(&String::from_utf8_lossy(&bytes), SKILL, VERSION))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", self.name(folder))),
        }
    }
}

fn named(text: &str) -> Result<Vec<Agent>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|name| {
            Agent::parse(name).ok_or_else(|| {
                let known: Vec<&str> = AGENTS.iter().map(|a| a.name()).collect();
                format!("agent `{name}` is not one of {}", known.join(", "))
            })
        })
        .collect()
}

fn install(place: &Place, agents: Option<Vec<Agent>>, force: bool) -> Result<String, String> {
    let agents = agents.unwrap_or_else(|| place.found());
    if agents.is_empty() {
        return Err("no agent found; name one: --agent claude,codex".to_owned());
    }
    let mut found = Vec::new();
    for folder in skill::folders(&agents, place.scope) {
        let state = place.read(folder)?;
        let kept = match state {
            Some(State::Edited) => Some("was changed"),
            Some(State::Newer) => Some("is from a newer asmway"),
            _ => None,
        };
        if let Some(why) = kept
            && !force
        {
            return Err(format!("{} {why}; to replace it: --force", place.name(folder)));
        }
        found.push((folder, state));
    }
    let mut said = String::new();
    for (folder, state) in found {
        let done = match state {
            Some(State::Current) => "current",
            Some(_) => "updated",
            None => "installed",
        };
        if state != Some(State::Current) {
            let path = place.path(folder);
            path.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, skill::stamp(SKILL, VERSION)))
                .map_err(|e| format!("cannot write {}: {e}", place.name(folder)))?;
        }
        let _ = writeln!(said, "{done} {}", place.name(folder));
    }
    Ok(said)
}

fn uninstall(place: &Place, agents: Option<Vec<Agent>>, force: bool) -> Result<String, String> {
    let folders = agents.map_or_else(|| FOLDERS.to_vec(), |a| skill::folders(&a, place.scope));
    let mut found = Vec::new();
    for folder in folders {
        match place.read(folder)? {
            Some(State::Edited) if !force => {
                return Err(format!("{} was changed; to remove it: --force", place.name(folder)));
            }
            Some(_) => found.push(folder),
            None => {}
        }
    }
    let mut said = String::new();
    for folder in found {
        let path = place.path(folder);
        std::fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", place.name(folder)))?;
        // The skill's own folder goes when nothing else is in it.
        if let Some(own) = path.parent() {
            let _ = std::fs::remove_dir(own);
        }
        let _ = writeln!(said, "removed {}", place.name(folder));
    }
    if said.is_empty() {
        "the skill is not installed\n".clone_into(&mut said);
    }
    Ok(said)
}

fn list(place: &Place) -> Result<String, String> {
    let mut said = String::new();
    for folder in FOLDERS {
        let state = match place.read(*folder)? {
            None => "not installed",
            Some(State::Current) => "current",
            Some(State::Outdated) => "outdated",
            Some(State::Newer) => "newer",
            Some(State::Edited) => "changed",
        };
        let readers: Vec<&str> = AGENTS.iter().filter(|a| a.reads(*folder, place.scope)).map(|a| a.name()).collect();
        let name = place.name(*folder);
        let _ = writeln!(said, "{name}  {state}  ({})", readers.join(", "));
    }
    Ok(said)
}

pub(crate) fn skill(args: &Args) -> Result<String, String> {
    let agents = args.value("--agent").map(named).transpose()?;
    let force = args.has("--force");
    let place = || if args.has("--user") { Place::user() } else { Place::project() };
    match args.plain.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["install"] => install(&place()?, agents, force),
        ["uninstall"] => uninstall(&place()?, agents, force),
        ["list"] => list(&place()?),
        _ => Err(args.needs("install, uninstall or list")),
    }
}
