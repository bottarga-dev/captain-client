# Captain client

The program and the Mac menu bar app that run agents for a [Captain](https://github.com/bottarga-uk/captain) team. They talk to Captain over HTTP only and share no code with it.

## Run agents on your computer

`crates/daemon` builds `captain`, the program that runs Claude Code on a team's issues. Then:

```
cargo build --release -p captain-daemon
./target/release/captain connect    # shows a code: confirm it at captain.bottarga.dev/link, on any device
./target/release/captain run
```

`captain connect` needs no browser on the computer, so it works on a server too. The Mac app does the same from its "Sign in with GitHub" button. Captain lives at https://captain.bottarga.dev; set `CAPTAIN_SITE` to use another address while developing. The page opens in a browser only for a person at a terminal, never from a script or a test, and never when `CAPTAIN_NO_BROWSER` is set. A token made by hand on the Machines page still works: `captain connect <address>` asks for it.

You do not choose repos. Agents work in one folder, `~/Captain` unless you pick another with `captain folder <folder>` (or in the app's Settings). The daemon fetches each repo your team has linked into `repos/` there the first time an issue needs it, and gives every issue its own copy under `work/`, so your other files are never touched.

To fetch and push, the daemon uses this computer's own GitHub sign-in. It tries git's own sign-in for https, then the sign-in of GitHub's program `gh`, then an SSH key. If GitHub refuses a repo, nothing is fetched: the app and the Machines page say which repo was refused and to run `gh auth login`, Captain stops giving this computer issues of that repo (other computers still get them, and the issue is not counted as failed), and the daemon asks GitHub again every ten minutes. If you already have a checkout you want used instead, `captain repo add <folder>` still works.

 Agents push to a branch named `captain/<issue>`. A copy is removed once everything in it is on GitHub. Runs use the Claude subscription you are signed in to with `claude`, not an API key from your environment.

### The fence

Every run, also captain, reviewer and release runs and [other agent programs](#other-agent-programs), is fenced in by the operating system. Whatever the run starts, a shell script, a Python or Node program, a Makefile, a script written first and started later, can write, delete and rename files only in:

- the issue's own copy of the repo, and the repo it was made from, where the copy's commits are kept
- the folders for temporary files (`/tmp`, `$TMPDIR`) and `/dev`
- Claude Code's own folders (`~/.claude`, `~/.claude.json`) and, on a Mac, your keychain, where Claude Code keeps its sign-in
- the folders build tools keep their downloads in, such as `~/.cargo`, `~/.npm`, `~/.cache`, `~/Library/Caches`, `~/.gradle`, `~/.m2` and `~/go`

Everywhere else a write fails with "Operation not permitted": your home folder, your other repos, the copies of other issues, Captain's own folder (but for the one folder in it where the [tests before review](#tests-before-review) of this issue keep their count). Reading, starting programs and the network are not fenced, so `git push`, `gh` and builds work as before.

On a Mac the run is started through `sandbox-exec`. On Linux it gets Landlock rules, which need Linux 5.19 or newer and no extra program. `captain run` says so if this computer cannot fence runs in, and then starts them without. The list of folders is `writable` in `crates/daemon/src/fence.rs`.

Four things to know:

- A Mac puts no fence inside a fence. A tool that makes its own, such as `swift build`, Bazel or a browser started by a test, must be told to go without (`swift build --disable-sandbox`, `--no-sandbox`), or it fails with `sandbox_apply: Operation not permitted`.
- `sudo` does not work inside the fence on either system.
- The fence is about files. It does not stop a force push or a merge, which happen on GitHub: protect the default branch there with a branch rule.
- The run can write in the repo its copy was made from, and the daemon's own git works there outside the fence. That git runs no hooks and no `core.fsmonitor`, so a script left there does not start. It does follow the repo's other settings, because your sign-in and Git LFS can depend on them. A run that sets a filter, `core.sshCommand` or `credential.helper` in the repo's git settings could still have the daemon start a program without the fence.

If a tool needs a folder that is not on the list, add it to `~/.captain/config.json` as `"writable": ["/a/folder"]`, with its full path. `"no_fence": true` starts runs without the fence.

### Tests before review

A repo can say how it is tested, in a file named `.captain.json` at its top:

```
{ "tests": { "command": "cargo test --workspace", "attempts": 3, "minutes": 15 } }
```

When an agent hands its work in, the daemon first runs that command in the agent's copy of the repo, in your login shell. If the tests pass, the work goes on to review. If they fail, or take longer than `minutes`, the hand-in is stopped and the same agent gets the output to fix the cause. After `attempts` failed tries (3 unless the file says otherwise) the agent is stopped and the issue goes back as failed, with the last output in its note, for a person to look at. Each result is written on the issue.

- The file is read from the default branch on GitHub when the run starts. A version that an agent changed or deleted on its own branch does not count until a person has merged it.
- Only work that is committed and pushed is tested, because that is what a reviewer gets. Otherwise the agent is told to commit and push first, which is no failed try. An issue that needed no change can be handed in without a branch.
- The failed tries are counted in a file per issue on this computer, so stopping Captain does not start the count again, and neither does an issue that is given back for another reason, such as the subscription's limit. The count ends when the tests pass, or when a person lets agents try again.
- A repo without the file, or without a command in it, is not tested, and the issue says so. A file that is there but damaged stops the hand-in, and the agent asks a person. Once it is mended on the default branch, the answer lets the agent go on.
- Other agent programs (below) cannot be checked this way: only Claude Code asks before it hands in. Their issues say that the tests were not run.

### Other agent programs

Issues can go to another agent program in place of Claude Code. Such programs print nothing a program can read, so the daemon starts one in a terminal of its own and reads its screen. You describe the program and the words on its screen under `agent` in `~/.captain/config.json`:

```json
"agent": {
  "name": "Codex",
  "program": "codex",
  "args": [
    "--sandbox", "workspace-write", "--ask-for-approval", "never",
    "--add-dir", "{git_copy}", "--add-dir", "{git}/objects", "--add-dir", "{git}/refs", "--add-dir", "{git}/logs",
    "-c", "sandbox_workspace_write.network_access=true",
    "-c", "projects={\"{folder}\"={trust_level=\"trusted\"}}",
    "-c", "mcp_servers.captain.url=\"{url}\"",
    "-c", "mcp_servers.captain.bearer_token_env_var=\"CAPTAIN_TOKEN\"",
    "-c", "mcp_servers.captain.default_tools_approval_mode=\"approve\"",
    "{prompt}"
  ],
  "ready": ["Ask Codex"],
  "busy": ["esc to interrupt"],
  "limit": ["usage limit"],
  "sign_in": ["Sign in"],
  "asks": ["Allow command", "trust these files"],
  "quiet": 5
}
```

- `{prompt}` is the task, `{url}` the address of Captain's tools (MCP over HTTP) and `{mcp_config}` a file that names them the way Claude Code reads it. A program whose arguments have no `{prompt}` gets the task pasted into its terminal once it waits for input.
- `{folder}` is the agent's copy of the repo. The copy is a git worktree, so git writes outside it: `{git}` is the folder of the repo the copy was made from, and `{git_copy}` the folder inside it that holds the copy's own state. A program that fences itself in needs these to commit.
- The credential for Captain's tools is in the program's environment as `CAPTAIN_TOKEN`, to send as a bearer token. It is never put in an argument, where other programs on the computer could read it.
- A turn is over when the screen shows one of the `ready` words, none of the `busy` words, and has not changed for `quiet` seconds. `limit`, `sign_in` and `asks` end the turn the way the same trouble does with Claude Code. Words the program only shows back from the issue do not count.
- `resume` holds the arguments for a later turn of the same issue. Leave it out and every turn starts anew and is told the whole issue again.
- The program runs inside [the fence](#the-fence). The folder it keeps its own files in is not on the fence's list, so add it, such as `"writable": ["/Users/you/.codex"]` beside `agent`. On a Mac a program that fences in its own commands must be told not to, since a Mac puts no fence inside a fence.
- What is on the screen stays on this computer, in the run's `screen.log`. Captain hears only "Starting" and "Working".

The example above ran an issue to the end with Codex 0.180.0 on a Mac, on 1 January 2027: Codex changed a file, committed, pushed and called `finish_issue`. Each setting is there because the run stopped without it:

- `projects={...}` marks the copy as trusted. Without it Codex asks "Trust this folder?" at every start and waits. If it still asks, `asks` ends the turn and the issue is given back with the reason.
- The four `--add-dir` let git commit from inside Codex's sandbox, which otherwise keeps git's folders read-only. `network_access` lets it push.
- `default_tools_approval_mode` lets Codex call Captain's tools. With approvals off it refuses them otherwise.
- There is no `resume` on purpose. `codex resume --last` continues the newest conversation on the computer, which is another issue's when several agents work at once.

Only one turn was tried: a question to a person, a sent-back issue and a usage limit were not. Check the words against what your version shows. Captains, the reviewer and release runs still use Claude Code.

### Restarts and updates

Stopping `captain run`, quitting the Mac app, updating either, or a crash loses no work. The daemon writes each run to `~/.captain/runs.json` as it changes: the issue, its copy of the repo, the Claude Code conversation, and whether a turn was under way. A clean stop also tells Captain that the computer is stopping. Captain keeps an issue with its computer for twenty minutes after it last heard from it, so a restart within that time keeps every issue.

At the next start, before it takes new work, the daemon:

- stops any agent that a killed daemon left running, so that two never work on one issue,
- continues each run in the same conversation with Claude Code's own `--resume`, and tells the agent it was interrupted,
- makes a copy of the repo again, in the same place, if it was deleted meanwhile. Commits are kept; what was not committed is gone, and the agent is told.

If a run cannot go on, the issue is given back with a note that says why: Claude Code no longer has the conversation, the copy cannot be made again, or the computer stopped three times in a row in the middle of the same issue.

### Captains and the reviewer

On the Machines page you can allow captain and reviewer runs on your computer. A captain is a short run that orders one column of a board. The reviewer reads a finished pull request in its own copy of the repo, at the commit it is asked about, and approves it or sends it back.

The reviewer's computer also merges what was approved, with GitHub's program: `gh pr merge <number> --squash --match-head-commit <commit>`. So `gh` must be installed and signed in there (`gh auth login`). GitHub refuses the merge if the pull request has a newer commit than the one that was reviewed, and the repo's own rules always apply.

The same computer publishes releases. When a milestone is finished, a short run chooses the version and writes the notes. Once the release is approved, the computer makes a draft in each repo with `gh release create v<version> --draft`, and when every repo has its draft it publishes them with `gh release edit v<version> --draft=false`. A release that is already public is never changed.

## The Mac app

`crates/app` is the same engine with a face: a Mac app with its icon in the Dock and a window, an icon in the menu bar that shows what the agents do, and notifications for questions, stopped agents, finished work and the subscription limit. Each kind of notification has its own switch. It is built with Tauri and uses `captain_daemon` directly, so `captain run` and the app never differ. Run one or the other, not both.

Opening Captain, or a click on its Dock icon, shows the window. Closing the window puts it away and the agents go on; the menu bar icon and the Dock bring it back, and Quit is in the menu bar icon's menu. Started at login, Captain keeps its window closed.

It only builds on a Mac. The "Mac app" workflow builds it and keeps `Captain.app` as a download on the run's page. It runs only when someone starts it by hand, from the Actions page; pull requests are checked by a compile for a Mac instead. To build it yourself:

```
cd crates/app && npx @tauri-apps/cli@2 build
```

The app is not signed with an Apple Developer account yet, so the first time, right-click it and choose Open, or allow it under System Settings, Privacy and Security.

## Test it

`cargo test --workspace` runs the unit tests, and starts real programs inside the fence to see that a delete outside a run's copy fails. `cargo test -p captain-daemon --test fence -- --ignored` does the same with the real Claude Code, signed in as you are. `scripts/check-app.sh` checks that the menu bar app still compiles for a Mac, from any computer.

`tests/daemon.test.js` runs the real program against the real Captain server, a real git repo and a stand-in for Claude Code. It needs a checkout of the captain repo with `npm ci` and `npm run build:web` done in it:

```
CAPTAIN_SERVER=../captain node --test tests/*.test.js
```

On GitHub this test runs only once the repository has a `CAPTAIN_READ_KEY` secret: the private half of a read-only deploy key added to the captain repo.
