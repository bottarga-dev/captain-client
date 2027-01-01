//! Fences a run in with the operating system: whatever the run starts, in whatever language, can
//! only write, delete and rename files in the run's own copy of the repo, in the folders for
//! temporary files, and in the folders Claude Code and build tools keep their own files in.
//! Reading, running programs and the network are left alone.
//!
//! On a Mac the run is started through `sandbox-exec`. On Linux the process is given Landlock
//! rules before Claude Code starts in it. Both are inherited by every process the run starts, and
//! neither can be taken off again from inside.

use portable_pty::{Child, CommandBuilder, SlavePty};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Says why runs cannot be fenced in on this computer, or nothing if they can.
pub fn missing() -> Option<String> {
    os::missing()
}

/// Where a run in this folder may write. `more` is what the person added in the configuration.
/// The folders are given as the system itself names them, with links followed.
pub fn writable(folder: &Path, more: &[PathBuf]) -> Vec<PathBuf> {
    let home = std::env::home_dir().unwrap_or_default();
    let named = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut list = vec![folder.to_path_buf()];
    // A copy keeps its commits in the repo it was made from.
    list.extend(git_folder(folder));
    list.extend(["/tmp", "/var/tmp", "/dev"].map(PathBuf::from));
    list.push(std::env::temp_dir());
    if cfg!(target_os = "macos") {
        // Where the system gives every program its temporary and cache folders.
        list.push("/private/var/folders".into());
        // Claude Code keeps its sign-in in the keychain, and saves a renewed one there.
        list.push(home.join("Library/Keychains"));
        list.extend(["Library/Caches", "Library/Developer", "Library/pnpm"].map(|p| home.join(p)));
    } else {
        // Programs set up their own fences and limits by writing here. The system decides who may.
        list.push("/proc".into());
        list.extend(named("XDG_RUNTIME_DIR"));
    }
    // Claude Code's own files.
    list.push(named("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")));
    list.extend([".claude.json", ".local/state/claude", ".local/share/claude"].map(|p| home.join(p)));
    // Where build tools keep what they download and what they have built before.
    list.push(named("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache")));
    list.extend(["CARGO_HOME", "RUSTUP_HOME", "GOPATH", "GOMODCACHE", "GOCACHE", "GRADLE_USER_HOME", "PNPM_HOME", "BUN_INSTALL", "npm_config_cache"].into_iter().filter_map(named));
    list.extend(
        [".cargo", ".rustup", ".npm", ".yarn", ".pnpm-store", ".local/share/pnpm", ".bun", ".deno", "go", ".gradle", ".m2", ".ivy2", ".sbt", ".gem", ".bundle", ".nuget", ".pub-cache", ".composer", ".cocoapods", ".swiftpm", ".local/state/fnm_multishells"]
            .map(|p| home.join(p)),
    );
    // A name from the environment that opens the home folder, or all of the disk, would be no fence at all.
    let home = real(&home);
    let mut list: Vec<PathBuf> = list.iter().filter(|p| p.is_absolute()).map(|p| real(p)).filter(|p| !home.starts_with(p)).collect();
    list.extend(more.iter().filter(|p| p.is_absolute()).map(|p| real(p)));
    list.sort();
    list.dedup();
    list
}

/// The folder a copy's commits are kept in, if it lies outside the copy. The copy names it in a file that the run
/// can change, so it counts only if the repo there knows the copy too. Otherwise a run could open any repo for its next turn.
fn git_folder(folder: &Path) -> Option<PathBuf> {
    let out = crate::git::command().arg("-C").arg(folder).args(["rev-parse", "--path-format=absolute", "--git-common-dir"]).stdin(std::process::Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let repo = Path::new(String::from_utf8_lossy(&out.stdout).trim()).canonicalize().ok()?;
    let copy = folder.canonicalize().ok()?;
    let knows = std::fs::read_dir(repo.join("worktrees")).ok()?.flatten().any(|entry| {
        // Holds the path of the copy's own `.git`, which newer versions of git can write as seen from here.
        let Ok(text) = std::fs::read_to_string(entry.path().join("gitdir")) else { return false };
        let there = entry.path().join(text.trim());
        there.file_name().is_some_and(|name| name == ".git") && there.parent().and_then(|p| p.canonicalize().ok()).is_some_and(|p| p == copy)
    });
    knows.then_some(repo)
}

/// The path as the system names it. A part that does not exist yet is kept as it is written.
fn real(path: &Path) -> PathBuf {
    let mut rest = vec![];
    let mut known = path;
    loop {
        if let Ok(found) = known.canonicalize() {
            return rest.iter().rev().fold(found, |path, part| path.join(part));
        }
        match (known.parent(), known.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                known = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The command that starts `program` fenced in. Fails only where `missing` says why.
pub fn command(program: &str, writable: &[PathBuf]) -> std::result::Result<Command, String> {
    match missing() {
        Some(why) => Err(why),
        None => os::command(program, writable),
    }
}

/// Starts a program fenced in, in a terminal of its own. This side of the terminal is closed here afterwards.
pub fn spawn_in_terminal(terminal: Box<dyn SlavePty + Send>, command: CommandBuilder, writable: &[PathBuf]) -> std::result::Result<Box<dyn Child + Send + Sync>, String> {
    match missing() {
        Some(why) => Err(why),
        None => os::spawn_in_terminal(terminal, command, writable),
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use std::ffi::OsStr;

    const PROGRAM: &str = "/usr/bin/sandbox-exec";

    pub fn missing() -> Option<String> {
        (!Path::new(PROGRAM).is_file()).then(|| format!("this Mac has no {PROGRAM}"))
    }

    pub fn command(program: &str, writable: &[PathBuf]) -> std::result::Result<Command, String> {
        there(program, std::env::var_os("PATH").as_deref())?;
        let mut command = Command::new(PROGRAM);
        command.args(["-p", &profile(writable)?, program]);
        Ok(command)
    }

    pub fn spawn_in_terminal(terminal: Box<dyn SlavePty + Send>, mut command: CommandBuilder, writable: &[PathBuf]) -> std::result::Result<Box<dyn Child + Send + Sync>, String> {
        let program = command.get_argv().first().ok_or("no program is named")?.to_string_lossy().into_owned();
        there(&program, command.get_env("PATH"))?;
        command.get_argv_mut().splice(0..0, [PROGRAM.into(), "-p".into(), profile(writable)?.into()]);
        terminal.spawn_command(command).map_err(|e| e.to_string())
    }

    /// `sandbox-exec` starts well also when the program does not exist, and that would look like a run that failed.
    fn there(program: &str, path: Option<&OsStr>) -> std::result::Result<(), String> {
        let found = match Path::new(program) {
            p if p.is_absolute() => p.is_file(),
            // Counted from the folder the run starts in, which is not known here.
            _ if program.contains('/') => true,
            p => path.is_some_and(|path| std::env::split_paths(path).any(|folder| folder.join(p).is_file())),
        };
        if found { Ok(()) } else { Err(format!("{program} is not on this computer")) }
    }

    /// The rules, in the system's own language. A later rule wins over an earlier one.
    pub fn profile(writable: &[PathBuf]) -> std::result::Result<String, String> {
        let mut rules = String::from("(version 1)(allow default)(deny file-write*)(allow file-write*");
        for path in writable {
            let path = path.to_str().ok_or_else(|| format!("The name of {} is not plain text", path.display()))?;
            let quoted = path.replace('\\', "\\\\").replace('"', "\\\"");
            rules += &format!(" (subpath \"{quoted}\")");
            // Claude Code saves this file by writing a new one beside it, and locks it with another.
            if path.ends_with("/.claude.json") {
                let exact: String = path.chars().flat_map(|c| if c.is_ascii_alphanumeric() || c == '/' { vec![c] } else { vec!['\\', c] }).collect();
                rules += &format!(" (regex #\"^{exact}\\.[A-Za-z0-9.]+$\")");
            }
        }
        // `ps` and `top` need the rights of the system to run at all, and the system gives those to nothing inside a fence.
        // Neither can write or start anything, so they run outside it.
        rules += ")(allow process-exec (with no-sandbox) (literal \"/bin/ps\") (literal \"/usr/bin/top\"))";
        Ok(rules)
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;

    // Landlock, as in the kernel's linux/landlock.h. The numbers of the calls are the same on every kind of processor.
    const CREATE_RULESET: libc::c_long = 444;
    const ADD_RULE: libc::c_long = 445;
    const RESTRICT_SELF: libc::c_long = 446;
    const WRITE_FILE: u64 = 1 << 1;
    const REMOVE_DIR: u64 = 1 << 4;
    const REMOVE_FILE: u64 = 1 << 5;
    const MAKE_CHAR: u64 = 1 << 6;
    const MAKE_DIR: u64 = 1 << 7;
    const MAKE_REG: u64 = 1 << 8;
    const MAKE_SOCK: u64 = 1 << 9;
    const MAKE_FIFO: u64 = 1 << 10;
    const MAKE_BLOCK: u64 = 1 << 11;
    const MAKE_SYM: u64 = 1 << 12;
    /// Moving a file to another folder. Without it, the first version refuses every such move, also inside the copy.
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;

    #[repr(C, packed)]
    struct Beneath {
        allowed: u64,
        folder: libc::c_int,
    }

    /// Which version of Landlock the kernel has, or a number below one if none.
    fn version() -> libc::c_long {
        // SAFETY: a plain system call that only asks a question.
        unsafe { libc::syscall(CREATE_RULESET, std::ptr::null::<u8>(), 0usize, 1u32) }
    }

    pub fn missing() -> Option<String> {
        match version() {
            v if v >= 2 => None,
            1 => Some("this Linux is older than 5.19, whose Landlock cannot yet tell a move inside a folder from a move out of it".into()),
            _ => Some("this Linux has Landlock switched off or is older than 5.13".into()),
        }
    }

    /// Prepares the rules. They hold for nothing until a process puts them on itself with `enter`.
    fn rules(writable: &[PathBuf]) -> std::result::Result<OwnedFd, String> {
        let wrong = |what: &str| format!("Landlock refused {what}: {}", std::io::Error::last_os_error());
        let everything = WRITE_FILE | REMOVE_DIR | REMOVE_FILE | MAKE_CHAR | MAKE_DIR | MAKE_REG | MAKE_SOCK | MAKE_FIFO | MAKE_BLOCK | MAKE_SYM | REFER | if version() >= 3 { TRUNCATE } else { 0 };
        // SAFETY: the kernel reads eight bytes from a value that is eight bytes long.
        let made = unsafe { libc::syscall(CREATE_RULESET, &everything as *const u64, 8usize, 0u32) };
        if made < 0 {
            return Err(wrong("the rules"));
        }
        // SAFETY: the call just gave this number to this process, and nothing else holds it.
        let rules = unsafe { OwnedFd::from_raw_fd(made as libc::c_int) };
        for path in writable {
            // A folder that is not there needs no rule: nothing in it can be written anyway.
            let Ok(open) = std::fs::File::options().read(true).custom_flags(libc::O_PATH | libc::O_CLOEXEC).open(path) else { continue };
            let folder = open.metadata().is_ok_and(|m| m.is_dir());
            let rule = Beneath { allowed: if folder { everything } else { everything & (WRITE_FILE | TRUNCATE) }, folder: open.as_raw_fd() };
            // SAFETY: the kernel reads the rule, which lives until the call returns.
            if unsafe { libc::syscall(ADD_RULE, rules.as_raw_fd(), 1u32, &rule as *const Beneath, 0u32) } < 0 {
                return Err(wrong(&format!("a rule for {}", path.display())));
            }
        }
        Ok(rules)
    }

    /// Puts the rules on the calling thread for good, and on every process it starts from then on.
    fn enter(rules: &OwnedFd) -> std::io::Result<()> {
        // Landlock asks for the first call: the thread can no longer gain rights, such as with sudo.
        // SAFETY: two plain system calls. Nothing is allocated and no lock is taken, so this may also run after a fork.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 || libc::syscall(RESTRICT_SELF, rules.as_raw_fd(), 0u32) != 0 } {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn command(program: &str, writable: &[PathBuf]) -> std::result::Result<Command, String> {
        let rules = rules(writable)?;
        let mut command = Command::new(program);
        // SAFETY: between the fork and the start of the program, only the system calls in `enter` are made.
        unsafe { command.pre_exec(move || enter(&rules)) };
        Ok(command)
    }

    /// The terminal's library lets nothing run between fork and exec. So a thread made for this one start puts the
    /// rules on itself, which the program inherits, and ends. The daemon's other threads are not fenced in.
    pub fn spawn_in_terminal(terminal: Box<dyn SlavePty + Send>, command: CommandBuilder, writable: &[PathBuf]) -> std::result::Result<Box<dyn Child + Send + Sync>, String> {
        let rules = rules(writable)?;
        std::thread::spawn(move || {
            enter(&rules).map_err(|e| format!("Landlock refused to start: {e}"))?;
            terminal.spawn_command(command).map_err(|e| e.to_string())
        })
        .join()
        .map_err(|_| "the thread that starts it broke off".to_string())?
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod os {
    use super::*;

    pub fn missing() -> Option<String> {
        Some("Captain can only do that on a Mac and on Linux".into())
    }

    pub fn command(_: &str, _: &[PathBuf]) -> std::result::Result<Command, String> {
        Err(missing().unwrap_or_default())
    }

    pub fn spawn_in_terminal(_: Box<dyn SlavePty + Send>, _: CommandBuilder, _: &[PathBuf]) -> std::result::Result<Box<dyn Child + Send + Sync>, String> {
        Err(missing().unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_may_write_in_its_copy_and_not_beside_it() {
        let root = real(&std::env::temp_dir()).join(format!("captain-fence-{}", crate::uuid()));
        let copy = root.join("work/CAP-1");
        std::fs::create_dir_all(&copy).unwrap();
        let list = writable(&copy, &[root.join("more"), "relative".into()]);
        assert!(list.contains(&copy) && list.contains(&root.join("more")), "{list:?}");
        assert!(list.iter().all(|p| p.is_absolute()));
        let home = real(&std::env::home_dir().unwrap());
        for outside in [home.clone(), home.join("Documents"), home.join(".ssh"), home.join(".captain"), "/".into(), "/usr".into(), "/etc".into()] {
            assert!(!list.iter().any(|p| outside.starts_with(p)), "{} must stay closed", outside.display());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_rules_name_folders_exactly() {
        let rules = os::profile(&["/Users/a \"b\"/work".into(), "/Users/a/.claude.json".into()]).unwrap();
        assert!(rules.starts_with("(version 1)(allow default)(deny file-write*)(allow file-write*"), "{rules}");
        assert!(rules.contains(r#"(subpath "/Users/a \"b\"/work")"#), "{rules}");
        assert!(rules.contains(r##"(regex #"^/Users/a/\.claude\.json\.[A-Za-z0-9.]+$")"##), "{rules}");
    }
}
