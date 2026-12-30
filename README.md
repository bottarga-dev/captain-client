# Captain client

The program and the Mac menu bar app that run agents for a [Captain](https://github.com/bottarga-uk/captain) team. They talk to Captain over HTTP only and share no code with it.

## Run agents on your computer

`crates/daemon` builds `captain`, the program that runs Claude Code on a team's issues. On the Captain website, open Machines and connect a computer. Then:

```
cargo build --release -p captain-daemon
./target/release/captain connect https://your-captain-address    # paste the token when asked
./target/release/captain repo add ~/code/my-repo
./target/release/captain run
```

Each issue gets its own copy of the repo under `~/.captain/work`, so your own files stay as they are. Agents push to a branch named `captain/<issue>`. A copy is removed once everything in it is on GitHub. Runs use the Claude subscription you are signed in to with `claude`, not an API key from your environment.

## The menu bar app

`crates/app` is the same engine with a face: an icon in the Mac menu bar that shows what the agents do, a small window under it, and notifications for questions, stopped agents, finished work and the subscription limit. Each kind of notification has its own switch. It is built with Tauri and uses `captain_daemon` directly, so `captain run` and the app never differ. Run one or the other, not both.

It only builds on a Mac. The "Mac app" workflow builds it and keeps `Captain.app` as a download on the run's page. To build it yourself:

```
cd crates/app && npx @tauri-apps/cli@2 build
```

The app is not signed with an Apple Developer account yet, so the first time, right-click it and choose Open, or allow it under System Settings, Privacy and Security.

## Test it

`cargo test --workspace` runs the unit tests. `scripts/check-app.sh` checks that the menu bar app still compiles for a Mac, from any computer.

`tests/daemon.test.js` runs the real program against the real Captain server, a real git repo and a stand-in for Claude Code. It needs a checkout of the captain repo with `npm ci` and `npm run build:web` done in it:

```
CAPTAIN_SERVER=../captain node --test tests/*.test.js
```

On GitHub this test runs only once the repository has a `CAPTAIN_READ_KEY` secret: the private half of a read-only deploy key added to the captain repo.
