#!/usr/bin/env node
// Stands in for an agent program that only draws a screen. It waits in its terminal for a task to be
// pasted, works on it with the real Captain tools, and then waits again, as such programs do.
import { execSync } from "node:child_process";
import { writeFileSync } from "node:fs";

const url = process.env.CAPTAIN_MCP_URL, token = process.env.CAPTAIN_TOKEN;
if (process.argv.slice(2).join(" ").includes(token)) throw new Error("The credential must not be in an argument");
const tool = async (name, input) => {
  const r = await fetch(url, { method: "POST", headers: { authorization: `Bearer ${token}` }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: input } }) });
  const { result } = await r.json();
  if (result.isError) throw new Error(result.content[0].text);
  return JSON.parse(result.content[0].text);
};

// A pasted task arrives between the terminal's paste marks, and Return sends it.
process.stdin.setRawMode(true);
process.stdout.write("\x1b[2J\x1b[HStand-in agent\r\nready> ");
let typed = "";
for await (const chunk of process.stdin) {
  typed += chunk;
  const task = /\x1b\[200~([\s\S]*)\x1b\[201~\r/.exec(typed);
  if (!task) continue;
  typed = "";
  // The task is shown back, as a real program does. It talks about usage limits, which must not be taken for one.
  process.stdout.write(`\r\n${task[1].replace(/\n/g, "\r\n")}\r\n\r\nworking (esc to interrupt)\r\n`);
  const title = /Title: (.*)/.exec(task[1])[1], branch = /captain\/[A-Z]+-\d+/.exec(task[1])[0];
  const answer = /The answer: (.*)/.exec(task[1])?.[1];
  if (title === "Ask" && !answer) {
    await tool("ask_human", { question: "Which colour?" });
    process.stdout.write("\x1b[2J\x1b[HAsked.\r\nready> ");
    continue;
  }
  writeFileSync("work.txt", `screen: ${answer ?? title}`);
  execSync(`git add -A && git -c user.name=t -c user.email=t@t commit -qm work && git push -q origin HEAD:refs/heads/${branch}`);
  await tool("finish_issue", { summary: "Done on a screen" });
  process.stdout.write("\x1b[2J\x1b[HDone.\r\nready> ");
}
