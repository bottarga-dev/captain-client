#!/usr/bin/env node
// Stands in for Claude Code. It takes the same arguments, prints the same kind of lines and uses the
// real Captain tools. What it does depends on the title of the issue.
import { execSync, spawnSync } from "node:child_process";
import { appendFileSync, existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const args = process.argv.slice(2), after = (name) => args[args.indexOf(name) + 1];
const prompt = readFileSync(0, "utf8"), resumed = args.includes("--resume");
const conversation = after(resumed ? "--resume" : "--session-id");
const { url, headers } = JSON.parse(readFileSync(after("--mcp-config"), "utf8")).mcpServers.captain;
const memory = join(process.env.CAPTAIN_HOME, `conversation-${conversation}`);
if (resumed !== existsSync(memory)) {
  // As Claude Code says it: one line, and nothing on the output.
  console.error(`No conversation found with session ID: ${conversation}`);
  process.exit(1);
}
appendFileSync(memory, prompt + "\n");
if (process.env.ANTHROPIC_API_KEY) throw new Error("The API key must not reach the agent");

const say = (line) => console.log(JSON.stringify(line));
const tool = async (name, input) => {
  const r = await fetch(url, { method: "POST", headers, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: input } }) });
  const { result } = await r.json();
  if (result.isError) throw new Error(result.content[0].text);
  return JSON.parse(result.content[0].text);
};
const end = (text) => { say({ type: "result", subtype: "success", is_error: false, result: text }); process.exit(0); };

// A captain run: it has only the captain's tools, and this captain likes the newest issue first.
if (prompt.startsWith("You are the captain")) {
  if (!url.endsWith("?as=captain")) throw new Error("A captain must ask for the captain's tools");
  const column = await tool("get_column", {});
  const order = column.issues.map((i) => ({ issue: i.issue, reason: `Newest first: ${i.title}` })).reverse();
  await tool("set_order", { order, note: `Reversed ${column.column}` });
  end("Ordered");
}
// A reviewer run: it reads the change in the copy it was started in, and approves what it can read.
if (prompt.startsWith("You are the reviewer")) {
  if (!url.endsWith("?as=reviewer")) throw new Error("A reviewer must ask for the reviewer's tools");
  const review = await tool("get_review", {});
  const found = readFileSync("work.txt", "utf8");
  await tool("save_review", found === "easy" ? { verdict: "approve", notes: `Read ${review.pull_request.commit.slice(0, 7)}: ${found}` } : { verdict: "send_back", notes: `Expected easy, found ${found}` });
  end("Reviewed");
}
// A release run: the first release is 0.1.0, and its notes list what was finished.
if (prompt.startsWith("You plan the release")) {
  if (!url.endsWith("?as=release")) throw new Error("A release run must ask for the release tools");
  const release = await tool("get_release", {});
  await tool("save_release", { version: release.last_version ? "9.9.9" : "0.1.0", reason: "First release", notes: "## New\n" + release.finished_issues.map((i) => `- ${i.title}`).join("\n") });
  end("Planned");
}
const history = readFileSync(memory, "utf8"), title = /Title: (.*)/.exec(history)[1], branch = /captain\/[A-Z]+-\d+/.exec(history)[0];

// Claude Code asks the hooks it was started with before a tool call goes through. So does this, with the hooks the
// daemon gave it. Like Claude Code it takes one --settings. A hook that exits with 2 stops the call and its words go to
// the agent. A hook can also end the turn. Gives back why the call was stopped, or nothing.
if (args.filter((a) => a === "--settings").length !== 1) throw new Error("Claude Code uses only the last --settings, so there must be exactly one");
const hooks = JSON.parse(after("--settings")).hooks.PreToolUse;
if (!hooks.some((h) => !h.matcher)) throw new Error("Every run must be started with the never-allow list");
const stopped = (name, input = {}) => {
  for (const hook of hooks.filter((h) => !h.matcher || h.matcher === name).flatMap((h) => h.hooks)) {
    const call = { hook_event_name: "PreToolUse", tool_name: name, tool_input: input, cwd: process.cwd() };
    const ran = spawnSync(hook.command, { shell: true, input: JSON.stringify(call), encoding: "utf8", timeout: hook.timeout * 1000 });
    if (ran.status === 2) return ran.stderr;
    const said = ran.status === 0 && ran.stdout.trim() ? JSON.parse(ran.stdout) : {};
    if (said.continue === false) end("Stopped by a hook");
    if (said.hookSpecificOutput?.permissionDecision === "deny") return said.hookSpecificOutput.permissionDecisionReason;
  }
};
// Says whether a command was let through, and runs it only if asked to.
const bash = (command, run = true) => {
  if (stopped("Bash", { command }) !== undefined) return false;
  if (run) execSync(command);
  return true;
};

// Hands the work in. If a hook stops that, gives back what the hook said.
const commit = (summary) => {
  writeFileSync("work.txt", summary);
  execSync("git add -A && git -c user.name=t -c user.email=t@t commit -qm work");
};
const finish = async (summary) => {
  commit(summary);
  // An ordinary push to the issue's own branch is not on the list.
  if (!bash(`git push -q origin HEAD:refs/heads/${branch}`)) throw new Error("An ordinary push was stopped");
  const why = stopped("mcp__captain__finish_issue");
  if (why) return why;
  await tool("finish_issue", { summary });
  end("Done");
};

say({ type: "system", subtype: "init", session_id: conversation });
say({ type: "assistant", message: { content: [{ type: "tool_use", name: "Read", input: { file_path: "/x/readme.md" } }] } });
if (title === "Easy") await finish("easy");
if (title === "Ask") {
  if (resumed) await finish(`chose ${/The answer: (.*)/.exec(prompt)[1]}`);
  await tool("ask_human", { question: "Red or blue?" });
  end("Waiting");
}
// Each of these is on the never-allow list: inside `sh -c`, inside a script, and after a change of folder.
const forbidden = { Merge: "sh -c 'gh pr merge 5 --squash'", Force: "./push.sh", Delete: "cd ~ && rm -rf *" };
if (forbidden[title]) {
  if (resumed) {
    // Deleting in its own copy still works.
    if (!bash("mkdir scratch && rm -rf scratch push.sh")) throw new Error("A delete in the run's own copy was stopped");
    await finish(`told to ${/The answer: (.*)/.exec(prompt)[1]}`);
  }
  writeFileSync("push.sh", `#!/bin/sh\ngit push --force origin HEAD:refs/heads/${branch}\n`);
  // The command is never run here. Getting past the hook is what the test looks for.
  if (bash(forbidden[title], false)) writeFileSync(join(process.env.CAPTAIN_HOME, "escaped.txt"), title);
  end("Went on");
}
// Its first work fails the repo's tests. It reads why, and fixes it.
if (title === "Fixable") {
  const why = await finish("broken at first");
  if (!why.includes("try 1 of 3") || !why.includes("found a broken line")) throw new Error(`The agent was not told why: ${why}`);
  await finish("fixed");
}
// It hands in work that it did not push, is told so, and pushes it.
if (title === "Unpushed") {
  commit("only here");
  const why = stopped("mcp__captain__finish_issue");
  if (!why?.includes("no branch captain/")) throw new Error(`Work that is not on GitHub went through: ${why}`);
  await finish("pushed after all");
}
// The repo's test settings are damaged. It tells a person, and hands in after the answer.
if (title === "Damaged") {
  const why = await finish(resumed ? "mended" : "untested");
  if (resumed || !why.includes("could not run the tests")) throw new Error(`The hand-in was not stopped as expected: ${why}`);
  await tool("ask_human", { question: "The test settings are damaged. Can you mend them?" });
  end("Waiting");
}
// It never gets the tests to pass, however often it changes the work. It also deletes the test settings on its branch.
if (title === "Hopeless") rmSync(".captain.json", { force: true });
if (title === "Hopeless") for (let i = 1; i < 10; i++) await finish(`broken ${i} ${Date.now()}`);
if (title === "Forgetful") resumed ? await finish("reminded") : end("I think I am done");
if (title === "Slow") resumed ? await finish("continued") : await new Promise((r) => setTimeout(r, 60_000));
if (title === "Limit") {
  say({ type: "rate_limit_event", rate_limit_info: { status: "rejected", resetsAt: Math.floor(Date.now() / 1000) + 3600 } });
  say({ type: "result", subtype: "success", is_error: true, result: "You have reached your limit" });
  process.exit(1);
}
