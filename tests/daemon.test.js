// The real daemon against the real Captain Worker and a real git repo, with a stand-in for Claude Code.
// It needs a checkout of the captain repo, with `npm ci` and `npm run build:web` done in it:
//   CAPTAIN_SERVER=../captain node --test tests/*.test.js
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHmac } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { after, test } from "node:test";

const here = process.cwd(), server = process.env.CAPTAIN_SERVER && resolve(process.env.CAPTAIN_SERVER);
const fakeClaude = resolve("tests/fake-claude.js");
// The Worker's own test helper starts it, and expects to run from inside the captain checkout.
if (server) process.chdir(server);
const { SITE, signIn } = server ? await import(pathToFileURL(join(server, "tests/site.js")).href) : {};

const box = mkdtempSync(join(tmpdir(), "captain-daemon-")), home = join(box, "home"), origin = join(box, "remotes", "acme", "web.git"), clone = join(box, "clone"), folder = join(box, "work folder");
// The daemon fetches acme/web from here in place of GitHub.
const env = { ...process.env, CAPTAIN_HOME: home, CAPTAIN_GIT_BASE: `file://${join(box, "remotes")}`, ANTHROPIC_API_KEY: "must-not-leak" };
const program = resolve(here, process.env.CARGO_TARGET_DIR ?? "target", "debug/captain");
const captain = (args, input = "") => execFileSync(program, args, { env, input, encoding: "utf8" });
const git = (...args) => execFileSync("git", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }).trim();
let daemon, heard = "";
const start = () => {
  daemon = spawn(program, ["run"], { env });
  for (const s of [daemon.stdout, daemon.stderr]) s.on("data", (d) => (heard += d));
};
const stop = () => new Promise((done) => { daemon.on("exit", done); daemon.kill("SIGTERM"); });
after(() => { daemon?.kill("SIGKILL"); rmSync(box, { recursive: true, force: true, maxRetries: 5 }); });

test("the daemon works through issues", { skip: !server && "set CAPTAIN_SERVER to a checkout of the captain repo" }, async () => {
  execFileSync("cargo", ["build", "-q", "-p", "captain-daemon"], { stdio: "inherit", cwd: here });
  git("init", "-q", "--bare", "-b", "main", origin);
  git("clone", "-q", origin, clone);
  writeFileSync(join(clone, "readme.md"), "hello");
  git("-C", clone, "add", "-A");
  git("-C", clone, "-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "first");
  git("-C", clone, "push", "-q", "origin", "HEAD:main");
  writeFileSync(join(clone, "readme.md"), "my own unsaved change");

  const ada = await signIn("driver");
  const { slug } = (await ada.send("/api/teams", { name: "Drive", issue_key: "DR" })).data;
  const call = (op, input) => ada.call(slug, op, input);
  await call("link_repo", { id: 1 });
  await call("create_project", { name: "P", repos: [1] });
  const { token, agent } = await call("create_machine", { name: "laptop" });
  mkdirSync(home);
  assert.match(captain(["connect", SITE], token), /Connected to Drive as laptop/);
  // No repo is chosen: one working folder, and the daemon fetches what the team links.
  captain(["folder", folder]);
  const config = join(home, "config.json");
  // A stand-in for GitHub's program, which writes down what it was asked to merge.
  const gh = join(box, "gh"), merged = join(box, "merged.txt");
  // A squash merge makes a commit that is not the reviewed one. The stand-in tells this one when asked what the merge made.
  const squashed = "5a".repeat(20);
  writeFileSync(join(box, "squashed"), squashed);
  // The stand-in for gh writes down what it was asked, and keeps each release as a file that says whether it is a draft.
  writeFileSync(gh, `#!/bin/sh\necho "$@" >> "${merged}"\ncase "$1 $2" in\n"pr view") echo '{"baseRefName":"main","mergeCommit":{"oid":"'"$(cat "${box}/squashed")"'"}}';;\n"release view") cat "${box}/release-$3" 2>/dev/null || exit 1;;\n"release create") cat > "${box}/notes-$3"; echo true > "${box}/release-$3";;\n"release edit") echo false > "${box}/release-$3";;\nesac\n`);
  chmodSync(gh, 0o755);
  writeFileSync(config, JSON.stringify({ ...JSON.parse(readFileSync(config, "utf8")), claude: fakeClaude, gh }));

  const add = async (title) => (await call("save_issue", { title, status: "todo" })).number;
  const until = async (what, check) => {
    for (let i = 0; i < 150; i++) {
      if (await check()) return;
      await new Promise((r) => setTimeout(r, 200));
    }
    throw new Error(`Not reached: ${what}\n${heard}`);
  };
  const status = async (n) => (await call("get_issue", { issue: n })).status;
  const copies = () => (existsSync(join(home, "work/acme-web")) ? readdirSync(join(home, "work/acme-web")) : []);
  const pushed = (n) => git("-C", origin, "show", `captain/DR-${n}:work.txt`);
  const trail = async (n) => (await call("get_issue", { issue: n })).trail;
  const machine = async () => (await call("get_team")).agents.find((a) => a.id === agent.id).machine;

  const [easy, ask, forgetful] = [await add("Easy"), await add("Ask"), await add("Forgetful")];
  // A note the team writes for every agent reaches each run with its first prompt.
  await call("update_project", { id: (await call("get_team")).projects[0].id, note: "Do not change public routes" });
  start();
  await until("the easy issue is in review", async () => (await status(easy)) === "in_review");
  const prompts = readdirSync(home).filter((f) => f.startsWith("conversation-")).map((f) => readFileSync(join(home, f), "utf8"));
  assert.ok(prompts.length > 0 && prompts.every((p) => p.includes("<team-note>\nDo not change public routes\n</team-note>")));
  assert.equal(pushed(easy), "easy");

  // The trail gets what only this computer knows: the worker, the working copy with the commit it started from, and the push.
  const base = git("-C", origin, "rev-parse", "main"), tip = (n) => git("-C", origin, "rev-parse", `captain/DR-${n}`);
  const told = async (n, kind) => (await trail(n)).filter((e) => e.kind === kind);
  await until("the push is on the trail", async () => (await told(easy, "pushed")).length === 1);
  assert.match((await told(easy, "picked_up"))[0].text, /^Picked up, attempt 1, worker [123]\b/);
  const [copy] = await told(easy, "workspace"), [push] = await told(easy, "pushed");
  assert.deepEqual([copy.text, copy.data.base, copy.url], [`Made a working copy on branch captain/DR-${easy} from ${base.slice(0, 7)}`, base, `https://github.com/acme/web/commit/${base}`]);
  assert.deepEqual([push.text, push.data.head, push.url], [`Pushed ${tip(easy).slice(0, 7)} to captain/DR-${easy}`, tip(easy), `https://github.com/acme/web/commit/${tip(easy)}`]);
  await until("the machine shows as online", async () => (await machine()).online);
  await until("an agent that stops too early is reminded once", async () => (await status(forgetful)) === "in_review");

  // A question ends the run, and the answer continues the same conversation.
  await until("the question arrives", async () => (await call("needs_me")).questions.length === 1);
  await call("answer_question", { question: (await call("needs_me")).questions[0].question, answer: "blue" });
  await until("the answer is used", async () => (await status(ask)) === "in_review");
  assert.equal(pushed(ask), "chose blue");
  // Runs that go on at the same time have workers of their own, and each run is listed once however often it was continued.
  const workers = [];
  for (const n of [easy, ask, forgetful]) {
    await until(`the push of DR-${n} is on the trail`, async () => (await told(n, "pushed")).some((e) => e.data.head === tip(n)));
    assert.deepEqual([(await told(n, "workspace")).length, (await told(n, "pushed")).length], [1, 1]);
    workers.push((await told(n, "picked_up"))[0].data.worker);
  }
  assert.deepEqual(workers.toSorted(), ["1", "2", "3"]);
  await until("the copies are removed", () => copies().length === 0);
  assert.equal(readFileSync(join(clone, "readme.md"), "utf8"), "my own unsaved change");

  // A captain orders a column, on a machine whose owner allowed it. This one puts the newest first.
  const project = (await call("get_team")).projects[0].id;
  await call("update_agent", { id: agent.id, captains: true });
  await call("set_captain", { project, status: "backlog", machine: agent.id });
  const backlog = [];
  for (const title of ["One", "Two", "Three"]) backlog.push((await call("save_issue", { title })).number);
  await call("reorder_now", { project, status: "backlog" });
  const placed = async () => (await call("get_team")).issues.filter((i) => backlog.includes(i.number)).sort((a, b) => a.position - b.position);
  await until("the captain saves its order", async () => (await placed()).every((i) => i.position !== null));
  assert.deepEqual((await placed()).map((i) => i.title), ["Three", "Two", "One"]);
  assert.equal((await placed())[0].position_reason, "Newest first: Three");
  assert.equal((await call("get_team")).projects[0].captains.backlog.last_note, "Reversed Backlog");

  // A reviewer reads a finished pull request in its own copy, and its machine merges the commit it approved.
  // GitHub tells Captain about pull requests and checks, signed with the secret the local server uses.
  const github = async (event, payload) => {
    const body = JSON.stringify({ repository: { id: 1, full_name: "acme/web" }, ...payload });
    const signature = "sha256=" + createHmac("sha256", "dev").update(body).digest("hex");
    const r = await fetch(`${SITE}/api/github/webhook`, { method: "POST", headers: { "content-type": "application/json", "x-github-event": event, "x-hub-signature-256": signature }, body });
    assert.equal(r.status, 200);
  };
  await call("set_reviewer", { project, machine: agent.id });
  await call("update_project", { id: project, approvals: { done: false } });
  const reviewed = await add("Easy");
  await until("the work is handed in", async () => (await status(reviewed)) === "in_review");
  const head = git("-C", origin, "rev-parse", `captain/DR-${reviewed}`);
  await github("pull_request", { action: "opened", pull_request: { number: 21, html_url: "https://github.com/acme/web/pull/21", title: `DR-${reviewed} Easy`, body: "", state: "open", draft: false, merged: false, head: { ref: `captain/DR-${reviewed}`, sha: head }, user: { id: 424242, login: "bot" } } });
  await github("check_suite", { check_suite: { head_sha: head, status: "completed", conclusion: "success", app: { id: 5 } } });
  await until("the reviewer approves and its machine merges", async () => (await status(reviewed)) === "done");
  assert.equal(readFileSync(merged, "utf8").trim(), `pr merge 21 --repo acme/web --squash --match-head-commit ${head}\npr view 21 --repo acme/web --json mergeCommit,baseRefName`);
  // GitHub has not said that it merged. The trail has the merge commit from the reviewer's machine, apart from the reviewed one.
  const [merge] = (await trail(reviewed)).filter((e) => e.kind === "merged");
  assert.deepEqual([merge.data.sha, merge.data.head, merge.data.into, merge.url], [squashed, head, "main", `https://github.com/acme/web/commit/${squashed}`]);
  assert.match(merge.text, new RegExp(`^Merged acme/web#21 into main as ${squashed.slice(0, 7)}, by laptop, the reviewer's machine`));
  const review = (await call("get_issue", { issue: reviewed })).review;
  assert.deepEqual([review.verdict, review.notes, review.merge], ["approve", `Read ${head.slice(0, 7)}: easy`, "done"]);
  await until("the reviewer's copy is removed", () => copies().length === 0);

  // When a milestone is finished, a release run plans the release and the machine publishes it: a draft first, then public.
  const milestone = (await call("save_milestone", { project, name: "First" })).id;
  await call("save_issue", { issue: reviewed, milestone });
  const release = async () => (await call("get_team")).projects[0].releases[0];
  await until("the release is planned", async () => (await release())?.state === "waiting");
  assert.deepEqual([(await release()).version, (await release()).repos.map((r) => r.name)], ["0.1.0", ["acme/web"]]);
  await call("approve_release", { release: (await release()).id });
  await until("the release is published", async () => (await release()).state === "published");
  assert.deepEqual(readFileSync(merged, "utf8").trim().split("\n").filter((l) => /^release (create|edit)/.test(l)), ["release create v0.1.0 --repo acme/web --draft --title v0.1.0 --notes-file - --target main", "release edit v0.1.0 --repo acme/web --draft=false"]);
  assert.equal(readFileSync(join(box, "notes-v0.1.0"), "utf8"), "## New\n- Easy");
  assert.equal(readFileSync(join(box, "release-v0.1.0"), "utf8").trim(), "false");

  // What lands on the person's Needs me page is said at their computer, here an issue that waits for a go to start.
  await call("update_project", { id: project, approvals: { in_progress: true } });
  const held = await add("Easy");
  for (let i = 0; i < 300 && !heard.includes(`DR-${held} waits for your go to start`); i++) await new Promise((r) => setTimeout(r, 200));
  assert.match(heard, new RegExp(`DR-${held} waits for your go to start\\. Easy`));
  await call("save_issue", { issue: held, status: "backlog" });
  await call("update_project", { id: project, approvals: { in_progress: false } });

  // Taking an issue back stops its agent.
  const slow = await add("Slow");
  await until("the slow issue starts", () => heard.includes(`DR-${slow} Slow`));
  await call("take_back", { issue: slow });
  await call("move_issue", { issue: slow, status: "backlog" });
  await until("the agent is stopped", () => /0 of 3 workers busy/.test(captain(["status"])));
  assert.equal(await status(slow), "backlog");

  // Stopping the daemon keeps the claim, and the next start goes on where it was.
  const again = await add("Slow");
  await until("the second slow issue starts", () => heard.includes(`DR-${again} Slow`));
  await stop();
  assert.equal((await machine()).online, false);
  assert.equal(await status(again), "in_progress");
  assert.match(captain(["status"]), /not running|0 of/);
  start();
  await until("it goes on after a restart", async () => (await status(again)) === "in_review");
  assert.equal(pushed(again), "continued");

  // A plan limit gives the issue back without blaming it, and the machine waits.
  const limit = await add("Limit");
  await until("the machine pauses", async () => (await machine()).paused_until > Date.now());
  const after = await call("get_issue", { issue: limit });
  assert.deepEqual([after.status, after.attempts], ["todo", 0]);

  // A removed machine stops on its own.
  await call("revoke_agent", { id: agent.id });
  await until("the machine notices", () => heard.includes("no longer connected to the team"));
  await stop();
}, { timeout: 180_000 });

test("a computer connects by signing in on the website, with nothing to paste", { skip: !server && "set CAPTAIN_SERVER to a checkout of the captain repo" }, async () => {
  execFileSync("cargo", ["build", "-q", "-p", "captain-daemon"], { stdio: "inherit", cwd: here });
  const ada = await signIn("browser");
  const { slug } = (await ada.send("/api/teams", { name: "Harbour", issue_key: "HA" })).data;
  const fresh = join(box, "signed in");
  mkdirSync(fresh);
  const connecting = spawn(program, ["connect"], { env: { ...env, CAPTAIN_HOME: fresh, CAPTAIN_SITE: SITE }, stdio: ["ignore", "pipe", "inherit"] });
  let said = "";
  connecting.stdout.on("data", (d) => (said += d));
  const ended = new Promise((done) => connecting.on("exit", done));

  // The program shows a short code and where to enter it. A person does that on any device, signed in.
  for (let i = 0; i < 100 && !/enter the code \S+\s/.test(said); i++) await new Promise((r) => setTimeout(r, 100));
  const [, code] = said.match(/enter the code ([A-Z]{4}-[A-Z]{4})/);
  assert.ok(said.includes(`${SITE}/link\n`));
  assert.ok((await ada.send(`/api/link/${code}`)).data.name);
  assert.equal((await ada.send("/api/link", { code, team: slug })).status, 200);

  assert.equal(await ended, 0);
  assert.match(said, /Connected to Harbour as /);
  const team = await ada.call(slug, "get_team");
  assert.equal(team.agents.filter((a) => a.machine).length, 1);
  const kept = JSON.parse(readFileSync(join(fresh, "config.json"), "utf8")).teams;
  assert.deepEqual(kept.map((t) => [t.name, t.url]), [["Harbour", SITE]]);
});
