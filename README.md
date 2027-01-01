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

### What no agent may do

A short list of things is never done by an agent on its own, whatever its prompt, the issue, a project note or a file in the repo says:

- **Merging.** `gh pr merge`, the same asked of GitHub's API directly, `git merge` or `git pull <remote> <branch>` while the default branch is checked out, and any push to the default branch.
- **Force pushing.** `git push` with `--force`, `-f`, `--force-with-lease`, `--force-if-includes` or `--mirror`, and a push of a `+refspec`.
- **Deleting or moving files outside the issue's own copy of the repo.** `rm`, `rmdir`, `unlink`, `shred`, `trash` and `mv` on a path outside it, `git clean`, `git rm` and `git worktree remove` outside it, and `find` with `-delete` or with `-exec rm` that starts outside it. The computer's folders for temporary files (`/tmp`, `$TMPDIR`) are not counted as outside.

The daemon starts every Claude Code run, also captain, reviewer and release runs, with a hook that calls `captain guard` before each tool. The guard reads the command before it runs, and reads on into `sh -c`, `eval`, `$(...)`, text piped or fed to a shell, `trap`, and scripts that the command starts. It also follows what can be read in the line itself: variables set there, each value of a `for` loop, `{a,b}`, the arguments a script is given, and what `echo`, `printf` and `find` hand to `xargs`. A command on the list is not run. The guard posts a question on the issue that says what the agent tried and which command it was, and the run stops and waits like after any other question. Nobody can answer "go ahead": if it should happen, a person does it and tells the agent how to go on. If the guard itself cannot run, no tool runs. A command that takes it more than 5 seconds to read is refused as well.

An ordinary push to the issue's `captain/<issue>` branch, merging the default branch into the issue's own branch, and deletes inside the copy all work as before. The merge that the reviewer's computer does after approval is the daemon's own and is not affected.

The list is `Rule` in `crates/daemon/src/guard.rs`, with a test for each entry. The hook is given on the command line when the run starts, so a settings file in the repo cannot remove it or switch hooks off.

The guard reads commands; it does not fence the agent in. It stops what it can see is on the list. A path it cannot work out from the text, such as `rm -rf "$DIR"` with a variable set somewhere else, is let through, and so is a program in another language that does these things itself.

**Other agent programs are not guarded.** The hook is Claude Code's. If you set another program under `agent` (see below), nothing checks its commands against this list, so its own permission settings have to.

### Other agent programs

Issues can go to another agent program in place of Claude Code. Such programs print nothing a program can read, so the daemon starts one in a terminal of its own and reads its screen. You describe the program and the words on its screen under `agent` in `~/.captain/config.json`:

```json
"agent": {
  "name": "Codex",
  "program": "codex",
  "args": ["-c", "mcp_servers.captain.url=\"{url}\"", "-c", "mcp_servers.captain.bearer_token_env_var=\"CAPTAIN_TOKEN\"", "{prompt}"],
  "resume": ["resume", "--last", "-c", "mcp_servers.captain.url=\"{url}\"", "-c", "mcp_servers.captain.bearer_token_env_var=\"CAPTAIN_TOKEN\"", "{prompt}"],
  "ready": ["Ask Codex"],
  "busy": ["esc to interrupt"],
  "limit": ["usage limit"],
  "sign_in": ["Sign in"],
  "asks": ["Allow command"],
  "quiet": 5
}
```

- `{prompt}` is the task, `{url}` the address of Captain's tools (MCP over HTTP) and `{mcp_config}` a file that names them the way Claude Code reads it. A program whose arguments have no `{prompt}` gets the task pasted into its terminal once it waits for input.
- The credential for Captain's tools is in the program's environment as `CAPTAIN_TOKEN`, to send as a bearer token. It is never put in an argument, where other programs on the computer could read it.
- A turn is over when the screen shows one of the `ready` words, none of the `busy` words, and has not changed for `quiet` seconds. `limit`, `sign_in` and `asks` end the turn the way the same trouble does with Claude Code. Words the program only shows back from the issue do not count.
- `resume` holds the arguments for a later turn of the same issue. Leave it out and every turn starts anew and is told the whole issue again.
- What is on the screen stays on this computer, in the run's `screen.log`. Captain hears only "Starting" and "Working".

The example above is a starting point and has not been run against Codex itself: check the words against what your version shows, and give the program whatever permission settings you want it to work under. The list in "What no agent may do" is not enforced for it. Captains, the reviewer and release runs still use Claude Code.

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

`cargo test --workspace` runs the unit tests, among them one per entry of the never-allow list. `scripts/check-app.sh` checks that the menu bar app still compiles for a Mac, from any computer.

`tests/daemon.test.js` runs the real program against the real Captain server, a real git repo and a stand-in for Claude Code. It needs a checkout of the captain repo with `npm ci` and `npm run build:web` done in it:

```
CAPTAIN_SERVER=../captain node --test tests/*.test.js
```

On GitHub this test runs only once the repository has a `CAPTAIN_READ_KEY` secret: the private half of a read-only deploy key added to the captain repo.
