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

**The guard does not read the commands of other agent programs.** The hook is Claude Code's. For a program you set under `agent` (see below), only the `pre-push` hook and the stand-in for `gh` in the next section apply. Nothing stops its deletes outside the copy, so its own permission settings have to.

### Force pushes, the default branch and merges

The guard cannot read every command: a script an agent writes can push or merge in a way it does not see. Three more things stand behind it, for every agent program.

- Every copy gets a `pre-push` hook. git runs it for every push from the copy, whatever program started it, and the hook refuses a push to the default branch, a force push that drops commits, and deleting a branch on GitHub. The repo's own hooks run after it as before. The hook is set for the copy alone, so your own checkout of the same repo is not touched.
- Every run finds a stand-in for GitHub's program first on its `PATH`. It refuses `gh pr merge` and the calls of `gh api` that merge, delete a branch or move one by force, and hands everything else to the real `gh`.
- Both stop accidents only. A run can push with `--no-verify`, which skips every hook, change its copy's git settings, call the real `gh` by its full path, or talk to GitHub without either program. The tests that run before a hand-in (below) use your login shell, which can put the real `gh` first again; the hook still holds there. What holds for every program on every computer is a rule on GitHub. So Captain asks GitHub, when it first sees a repo and from time to time after, whether the default branch forbids force pushes and requires a pull request. A repo without such a rule is named in the app, by `captain run` and `captain status`, in a notification, and on the Machines page. Add the rule in the repo under Settings, Rules; the warning goes within ten minutes.

Captain asks with `gh`, so `gh` must be installed and signed in for the check. Rulesets can be read by anyone who can read the repo. The older branch protection shows its details to admins of the repo only: if the branch has one and this computer's sign-in cannot read it, Captain says nothing about that repo. The stand-in for `gh` and the hook need a Mac or Linux.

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

In the Mac app this is two numbers under Settings, On this computer. "Sessions at once" is how many issues this computer works on at the same time, up to what your team allows it on the Machines page. "Of these, with Codex" is how many of them go to the other program; Claude Code works on the rest. Choosing the first one for it writes the Codex settings below into the config, unless you described a program yourself. In `~/.captain/config.json` the two numbers are `sessions` (0 means as many as the team allows) and `agent_sessions` (leave it out and every issue goes to the other program). An issue keeps the program it started with.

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
- What is on the screen stays on this computer, in the run's `screen.log`. Captain hears only "Starting" and "Working".

The example above ran an issue to the end with Codex 0.180.0 on a Mac, on 1 January 2027: Codex changed a file, committed, pushed and called `finish_issue`. Each setting is there because the run stopped without it:

- `projects={...}` marks the copy as trusted. Without it Codex asks "Trust this folder?" at every start and waits. If it still asks, `asks` ends the turn and the issue is given back with the reason.
- The four `--add-dir` let git commit from inside Codex's sandbox, which otherwise keeps git's folders read-only. `network_access` lets it push.
- `default_tools_approval_mode` lets Codex call Captain's tools. With approvals off it refuses them otherwise.
- There is no `resume` on purpose. `codex resume --last` continues the newest conversation on the computer, which is another issue's when several agents work at once.

Only one turn was tried: a question to a person, a sent-back issue and a usage limit were not. Check the words against what your version shows. The guard in "What no agent may do" does not read its commands. Captains, the reviewer and release runs still use Claude Code.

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
