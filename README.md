# Captain client

The program and the Mac menu bar app that run agents for a [Captain](https://github.com/bottarga-uk/captain) team. They talk to Captain over HTTP only and share no code with it.

## Run agents on your computer

`crates/daemon` builds `captain`, the program that runs Claude Code on a team's issues. Then:

```
cargo build --release -p captain-daemon
./target/release/captain connect    # shows a code: confirm it at captain.bottarga.dev/link, on any device
./target/release/captain run
```

`captain connect` needs no browser on the computer, so it works on a server too. The Mac app does the same from its "Sign in with GitHub" button. Captain lives at https://captain.bottarga.dev; set `CAPTAIN_SITE` to use another address while developing. A token made by hand on the Machines page still works: `captain connect <address>` asks for it.

You do not choose repos. Agents work in one folder, `~/Captain` unless you pick another with `captain folder <folder>` (or in the app's Settings). The daemon fetches each repo your team has linked into `repos/` there the first time an issue needs it, and gives every issue its own copy under `work/`, so your other files are never touched.

To fetch and push, the daemon uses this computer's own GitHub sign-in. It tries git's own sign-in for https, then the sign-in of GitHub's program `gh`, then an SSH key. If GitHub refuses a repo, nothing is fetched: the app and the Machines page say which repo was refused and to run `gh auth login`, Captain stops giving this computer issues of that repo (other computers still get them, and the issue is not counted as failed), and the daemon asks GitHub again every ten minutes. If you already have a checkout you want used instead, `captain repo add <folder>` still works.

 Agents push to a branch named `captain/<issue>`. A copy is removed once everything in it is on GitHub. Runs use the Claude subscription you are signed in to with `claude`, not an API key from your environment.

### The fence

Every run, also captain, reviewer and release runs, is fenced in by the operating system. Whatever the run starts, a shell script, a Python or Node program, a Makefile, a script written first and started later, can write, delete and rename files only in:

- the issue's own copy of the repo, and the repo it was made from, where the copy's commits are kept
- the folders for temporary files (`/tmp`, `$TMPDIR`) and `/dev`
- Claude Code's own folders (`~/.claude`, `~/.claude.json`) and, on a Mac, your keychain, where Claude Code keeps its sign-in
- the folders build tools keep their downloads in, such as `~/.cargo`, `~/.npm`, `~/.cache`, `~/Library/Caches`, `~/.gradle`, `~/.m2` and `~/go`

Everywhere else a write fails with "Operation not permitted": your home folder, your other repos, the copies of other issues, Captain's own folder. Reading, starting programs and the network are not fenced, so `git push`, `gh` and builds work as before.

On a Mac the run is started through `sandbox-exec`. On Linux it gets Landlock rules, which need Linux 5.19 or newer and no extra program. `captain run` says so if this computer cannot fence runs in, and then starts them without. The list of folders is `writable` in `crates/daemon/src/fence.rs`.

Three things to know:

- A Mac puts no fence inside a fence. A tool that makes its own, such as `swift build`, Bazel or a browser started by a test, must be told to go without (`swift build --disable-sandbox`, `--no-sandbox`), or it fails with `sandbox_apply: Operation not permitted`.
- `sudo` does not work inside the fence on either system.
- The fence is about files. It does not stop a force push or a merge, which happen on GitHub: protect the default branch there with a branch rule.

If a tool needs a folder that is not on the list, add it to `~/.captain/config.json` as `"writable": ["/a/folder"]`. `"no_fence": true` starts runs without the fence.

### Captains and the reviewer

On the Machines page you can allow captain and reviewer runs on your computer. A captain is a short run that orders one column of a board. The reviewer reads a finished pull request in its own copy of the repo, at the commit it is asked about, and approves it or sends it back.

The reviewer's computer also merges what was approved, with GitHub's program: `gh pr merge <number> --squash --match-head-commit <commit>`. So `gh` must be installed and signed in there (`gh auth login`). GitHub refuses the merge if the pull request has a newer commit than the one that was reviewed, and the repo's own rules always apply.

The same computer publishes releases. When a milestone is finished, a short run chooses the version and writes the notes. Once the release is approved, the computer makes a draft in each repo with `gh release create v<version> --draft`, and when every repo has its draft it publishes them with `gh release edit v<version> --draft=false`. A release that is already public is never changed.

## The Mac app

`crates/app` is the same engine with a face: a Mac app with its icon in the Dock and a window, an icon in the menu bar that shows what the agents do, and notifications for questions, stopped agents, finished work and the subscription limit. Each kind of notification has its own switch. It is built with Tauri and uses `captain_daemon` directly, so `captain run` and the app never differ. Run one or the other, not both.

Opening Captain, or a click on its Dock icon, shows the window. Closing the window puts it away and the agents go on; the menu bar icon and the Dock bring it back, and Quit is in the menu bar icon's menu. Started at login, Captain keeps its window closed.

It only builds on a Mac. The "Mac app" workflow builds it and keeps `Captain.app` as a download on the run's page. To build it yourself:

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
