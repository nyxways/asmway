//! `asmway skill`: where the skill is written, what is kept and what is removed. The home folder is one of the test.

// The helpers are part of the tests.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const CLAUDE: &str = ".claude/skills/asmway/SKILL.md";
const SHARED: &str = ".agents/skills/asmway/SKILL.md";

/// A new folder with an empty home folder and a repository in it.
struct Place {
    home: PathBuf,
    repository: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&base);
        let place = Self { home: base.join("home"), repository: base.join("repository") };
        fs::create_dir_all(&place.home).unwrap();
        fs::create_dir_all(place.repository.join(".git")).unwrap();
        place
    }

    /// Whether it went well, and what it said.
    fn run_with(&self, folder: &Path, claude: Option<&Path>, line: &str) -> (bool, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_asmway"));
        command.current_dir(folder).arg("skill").args(line.split(' '));
        command.env("HOME", &self.home).env("USERPROFILE", &self.home).env_remove("CLAUDE_CONFIG_DIR");
        if let Some(claude) = claude {
            command.env("CLAUDE_CONFIG_DIR", claude);
        }
        let done = command.output().unwrap();
        let said = if done.status.success() { done.stdout } else { done.stderr };
        (done.status.success(), String::from_utf8(said).unwrap())
    }

    fn ok(&self, line: &str) -> String {
        let (ok, said) = self.run_with(&self.repository, None, line);
        assert!(ok, "{line}: {said}");
        said
    }

    fn refused(&self, line: &str) -> String {
        let (ok, said) = self.run_with(&self.repository, None, line);
        assert!(!ok, "{line}: {said}");
        said
    }
}

#[test]
fn agents_of_a_repository_are_found_by_their_folders() {
    let place = Place::new("skill-repository");
    assert!(place.refused("install").contains("--agent"));
    for folder in [".gemini", ".cursor"] {
        fs::create_dir(place.repository.join(folder)).unwrap();
    }
    assert_eq!(place.ok("install"), format!("installed {SHARED}\n"));
    assert!(fs::read_to_string(place.repository.join(SHARED)).unwrap().starts_with("---\nname: asmway\n"));
    let below = place.repository.join("src");
    fs::create_dir(&below).unwrap();
    let said = place.run_with(&below, None, "install --agent claude,codex");
    assert_eq!(said, (true, format!("installed {CLAUDE}\ncurrent {SHARED}\n")));
    assert!(place.refused("install --agent vim").contains("is not one of claude"));
    assert!(place.refused("explode").contains("needs install, uninstall or list"));
}

#[test]
fn a_changed_file_is_kept() {
    let place = Place::new("skill-changed");
    place.ok("install --agent claude,codex");
    let file = place.repository.join(CLAUDE);
    let written = fs::read_to_string(&file).unwrap();
    fs::write(&file, "mine\n").unwrap();
    assert!(place.ok("list").contains(&format!("{CLAUDE}  changed")));
    fs::remove_file(place.repository.join(SHARED)).unwrap();
    // When one file is kept, none is written or removed.
    assert!(place.refused("install --agent claude,codex").contains("--force"));
    assert!(!place.repository.join(SHARED).exists());
    assert!(place.refused("uninstall").contains("--force"));
    assert_eq!(place.ok("install --agent claude --force"), format!("updated {CLAUDE}\n"));
    assert_eq!(fs::read_to_string(&file).unwrap(), written);
    fs::write(file.with_file_name("notes.md"), "mine\n").unwrap();
    assert_eq!(place.ok("uninstall"), format!("removed {CLAUDE}\n"));
    assert!(file.with_file_name("notes.md").exists());
    assert!(place.ok("uninstall").contains("not installed"));
}

#[test]
fn the_home_folder() {
    let place = Place::new("skill-user");
    for folder in [".claude", ".codex"] {
        fs::create_dir(place.home.join(folder)).unwrap();
    }
    assert_eq!(place.ok("install --user"), format!("installed ~/{CLAUDE}\ninstalled ~/{SHARED}\n"));
    assert!(place.home.join(CLAUDE).is_file() && place.home.join(SHARED).is_file());
    assert!(!place.repository.join(".claude").exists());
    assert!(place.ok("list --user").contains(&format!("~/{CLAUDE}  current")));
    // Claude Code can be told to use another folder.
    let moved = place.home.join("moved");
    fs::create_dir(&moved).unwrap();
    let (ok, said) = place.run_with(&place.repository, Some(&moved), "install --user");
    assert!(ok && moved.join("skills/asmway/SKILL.md").is_file(), "{said}");
}
