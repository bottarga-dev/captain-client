//! What the daemon places around a run so that a force push, a push to the default branch and a merge are refused
//! whatever starts them: a `pre-push` hook that git runs in every copy, and a `gh` that comes first on the run's `PATH`.
//! Both stop accidents, not intent. A run can change its copy's git settings and can call the real `gh` by its full
//! path. The firm answer is a rule on GitHub, which `rules` asks about.

use crate::Result;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The hooks git runs in a copy. Each is the same program, which checks a push and then runs the repo's own hook.
/// Left out are the ones git calls many times a second, and the ones only a server runs.
const HOOKS: [&str; 15] = [
    "applypatch-msg",
    "commit-msg",
    "post-applypatch",
    "post-checkout",
    "post-commit",
    "post-merge",
    "post-rewrite",
    "pre-applypatch",
    "pre-auto-gc",
    "pre-commit",
    "pre-merge-commit",
    "pre-push",
    "pre-rebase",
    "prepare-commit-msg",
    "sendemail-validate",
];

const HOOK: &str = include_str!("hook.sh");
const GH: &str = include_str!("gh.sh");

/// Where the hooks and the stand-in for `gh` are kept, inside Captain's own folder.
#[derive(Debug, Clone)]
pub struct Tools {
    pub hooks: PathBuf,
    /// Goes first on the `PATH` of a run.
    pub bin: PathBuf,
}

/// Writes the hooks and the stand-in for `gh`. Run at every start, so a new version of Captain replaces the old ones.
pub fn install(home: &Path) -> Result<Tools> {
    let tools = Tools { hooks: home.join("guard").join("hooks"), bin: home.join("guard").join("bin") };
    for hook in HOOKS {
        program(&tools.hooks.join(hook), HOOK)?;
    }
    program(&tools.bin.join("gh"), GH)?;
    Ok(tools)
}

/// Writes a program in one step, so that a push never meets half of one.
fn program(path: &Path, text: &str) -> Result<()> {
    let folder = path.parent().ok_or("no folder")?;
    let failed = |e: std::io::Error| format!("Cannot write {}: {e}", path.display());
    std::fs::create_dir_all(folder).map_err(failed)?;
    if std::fs::read_to_string(path).is_ok_and(|now| now == text) {
        return Ok(());
    }
    let draft = folder.join(format!(".{}", crate::uuid()));
    std::fs::write(&draft, text).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o755)).map_err(failed)?;
    }
    std::fs::rename(&draft, path).map_err(failed)
}

/// Sets the hooks for one copy and tells them its default branch. The setting is the copy's own: the repo it was made
/// from and its other copies keep their hooks, and it goes when the copy is removed.
pub fn protect(copy: &Path, hooks: &Path, default_branch: &str) -> Result<()> {
    let hooks = hooks.to_str().ok_or("The name of Captain's folder is not plain text")?;
    let git = |args: &[&str]| -> Result<String> {
        let out = Command::new("git").arg("-C").arg(copy).args(args).stdin(std::process::Stdio::null()).output().map_err(|e| format!("git did not start: {e}"))?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()) } else { Err(format!("Could not set the push hook for {}: {}", copy.display(), String::from_utf8_lossy(&out.stderr).trim())) }
    };
    // Settings of a single copy need a switch in the repo. With it on, a repo that says it has no files of its own
    // says so for its copies too, so that line moves to where only the repo itself reads it, as git's own tools move it.
    let repo = PathBuf::from(git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?);
    let (shared, own) = (repo.join("config"), repo.join("config.worktree"));
    let (shared, own) = (shared.to_str().ok_or("The repo's folder name is not plain text")?, own.to_str().ok_or("The repo's folder name is not plain text")?);
    if git(&["config", "--file", shared, "--get", "core.bare"]).is_ok_and(|bare| bare == "true") {
        git(&["config", "--file", own, "core.bare", "true"])?;
        git(&["config", "--file", shared, "--unset", "core.bare"])?;
    }
    git(&["config", "extensions.worktreeConfig", "true"])?;
    git(&["config", "--worktree", "core.hooksPath", hooks])?;
    git(&["config", "--worktree", "captain.defaultBranch", default_branch])?;
    Ok(())
}

/// The `PATH` of a run: the stand-in for `gh` first, then `own` if the run was given one, or everything the daemon itself has.
pub fn path(bin: &Path, own: Option<std::ffi::OsString>) -> std::ffi::OsString {
    let rest = own.or_else(|| std::env::var_os("PATH")).unwrap_or_default();
    std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&rest).filter(|dir| dir != bin))).unwrap_or(rest)
}
