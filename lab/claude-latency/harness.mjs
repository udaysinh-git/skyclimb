// Latency harness: launches headless Claude Code against the stub MCP server and times each turn.
// Usage: node harness.mjs --cell <name> --reps N [--model haiku] [--config default|stripped] [--batch] [--effort low] [--extra '<json array of args>'] [--env '<json>']
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DIR = path.dirname(fileURLToPath(import.meta.url));
const RUNS = path.join(DIR, "runs");
const SANDBOX = path.join(DIR, "sandbox");
fs.mkdirSync(RUNS, { recursive: true });
fs.mkdirSync(SANDBOX, { recursive: true });
const now = () => performance.timeOrigin + performance.now();

const argv = process.argv.slice(2);
const opt = (k, d) => {
  const i = argv.indexOf("--" + k);
  return i >= 0 ? argv[i + 1] : d;
};
const flag = (k) => argv.includes("--" + k);
const CELL = opt("cell", "test");
const REPS = Number(opt("reps", 1));
const MODEL = opt("model", null);
const CONFIG = opt("config", "stripped");
const BATCH = flag("batch");
const EFFORT = opt("effort", null);
const EXTRA = JSON.parse(opt("extra", "[]"));
const ENV = JSON.parse(opt("env", "{}"));
const TURN_TIMEOUT = Number(opt("timeout", 90000));

const SKY_TOOLS = ["mcp__sky__snapshot", "mcp__sky__act", ...(BATCH ? ["mcp__sky__batch"] : [])];
// Explicit deny list for the default configuration (everything that can touch the real system or start other work).
const DENY = "Bash,PowerShell,Edit,Write,NotebookEdit,WebFetch,WebSearch,Read,Glob,Grep,Agent,Skill,Monitor,LSP,Workflow,CronCreate,CronDelete,CronList,RemoteTrigger,PushNotification,ScheduleWakeup,EnterWorktree,ExitWorktree,SendMessage,TaskStop,ListAgents,ReportFindings,McpTaskCheck";
const SYS = "You operate a Windows desktop through the sky tools. snapshot() returns an outline with refs like e12; act(ref, op, value) acts on one ref and returns a diff." + (BATCH ? " batch(steps) runs several act steps in one call; prefer it when you already know every step." : "") + " Use refs from the latest outline. No explanations: call tools, then reply with one short line.";

const PROMPTS = {
  cold: "Take a snapshot of the window.",
  warm: "Turn off Transparency effects.",
  multi: "Turn on Dark mode, then set the accent colour to Blue, then click Save.",
};

function buildArgs(logFile) {
  const mcp = {
    mcpServers: {
      sky: {
        type: "stdio",
        command: "node",
        args: [path.join(DIR, "stub-mcp.mjs").replaceAll("\\", "/")],
        env: { STUB_LOG: logFile.replaceAll("\\", "/"), STUB_BATCH: BATCH ? "1" : "0", STUB_ACT_DELAY_MS: "30" },
      },
    },
  };
  const a = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--include-partial-messages",
    "--strict-mcp-config", "--mcp-config", JSON.stringify(mcp),
    "--allowedTools", SKY_TOOLS.join(","), "--permission-mode", "dontAsk", "--no-session-persistence"];
  if (MODEL) a.push("--model", MODEL);
  if (EFFORT) a.push("--effort", EFFORT);
  if (CONFIG === "stripped") {
    a.push("--tools", "", "--setting-sources", "", "--disable-slash-commands", "--system-prompt", SYS);
  } else {
    a.push("--disallowedTools", DENY, "--append-system-prompt", SYS);
  }
  a.push(...EXTRA);
  return a;
}

function readLog(file) {
  if (!fs.existsSync(file)) return [];
  return fs.readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
}

async function runOnce(rep) {
  const tag = `${CELL}-r${rep}-${Date.now()}`;
  const logFile = path.join(RUNS, `${tag}.mcp.jsonl`);
  const evFile = path.join(RUNS, `${tag}.events.jsonl`);
  const args = buildArgs(logFile);
  const ev = fs.createWriteStream(evFile);
  const STRIP_ENV = { CLAUDE_CODE_DISABLE_CLAUDE_MDS: "1", CLAUDE_CODE_DISABLE_AUTO_MEMORY: "1", DISABLE_AUTOUPDATER: "1", DISABLE_TELEMETRY: "1", DISABLE_ERROR_REPORTING: "1" };
  const env = { ...process.env, ...(CONFIG === "stripped" ? STRIP_ENV : {}), ...ENV };
  delete env.ANTHROPIC_API_KEY;
  const t0 = now();
  const child = spawn("claude", args, { cwd: SANDBOX, env, stdio: ["pipe", "pipe", "pipe"], shell: false });
  let stderr = "";
  child.stderr.on("data", (d) => (stderr += d));

  // Event stream with per-line timestamps.
  const listeners = new Set();
  let buf = "";
  child.stdout.on("data", (d) => {
    const t = now();
    buf += d;
    let i;
    while ((i = buf.indexOf("\n")) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      if (!line.trim()) continue;
      let j;
      try { j = JSON.parse(line); } catch { continue; }
      ev.write(JSON.stringify({ t, e: j }) + "\n");
      for (const l of listeners) l(t, j);
    }
  });
  const exited = new Promise((r) => child.on("exit", r));

  function turn(name, text, tSendOverride) {
    return new Promise((resolve) => {
      const rec = { name, apiCalls: [], toolUses: [], assistantMsgs: [] };
      let cur = null;
      const onEv = (t, j) => {
        if (j.type === "system" && j.subtype === "init" && !rec.init) rec.init = t;
        if (j.type === "stream_event") {
          const s = j.event;
          if (s.type === "message_start") {
            cur = { tStart: t, usage: s.message?.usage, model: s.message?.model, firstDelta: null, blocks: [] };
            rec.apiCalls.push(cur);
          } else if (s.type === "content_block_start" && cur) {
            cur.blocks.push({ t, type: s.content_block?.type, name: s.content_block?.name });
          } else if (s.type === "content_block_delta" && cur) {
            if (!cur.firstDelta) cur.firstDelta = t;
            if (!rec.firstToken) rec.firstToken = t;
            if (s.delta?.type !== "thinking_delta" && s.delta?.type !== "signature_delta" && !rec.firstVisible) rec.firstVisible = t;
          } else if (s.type === "message_delta" && cur) {
            cur.outUsage = s.usage;
            cur.tEnd = t;
          }
        } else if (j.type === "assistant") {
          const tu = (j.message?.content || []).filter((c) => c.type === "tool_use");
          rec.assistantMsgs.push({ t, toolUses: tu.length });
          for (const c of tu) rec.toolUses.push({ t, name: c.name, input: c.input });
        } else if (j.type === "result") {
          rec.tEnd = t;
          rec.result = { duration_ms: j.duration_ms, duration_api_ms: j.duration_api_ms, ttft_ms: j.ttft_ms, num_turns: j.num_turns, usage: j.usage, is_error: j.is_error, subtype: j.subtype, fast_mode_state: j.fast_mode_state, result: String(j.result || "").slice(0, 200), modelUsage: Object.keys(j.modelUsage || {}) };
          listeners.delete(onEv);
          clearTimeout(timer);
          resolve(rec);
        }
      };
      listeners.add(onEv);
      const timer = setTimeout(() => { listeners.delete(onEv); rec.timeout = true; resolve(rec); }, TURN_TIMEOUT);
      rec.tSend = tSendOverride ?? now();
      child.stdin.write(JSON.stringify({ type: "user", message: { role: "user", content: text } }) + "\n");
    });
  }

  const turns = [];
  turns.push(await turn("cold", PROMPTS.cold, t0));
  if (!turns[0].timeout && !turns[0].result?.is_error) {
    turns.push(await turn("warm", PROMPTS.warm));
    if (!turns[1].timeout) turns.push(await turn("multi", PROMPTS.multi));
  }
  child.stdin.end();
  const killer = setTimeout(() => child.kill(), 10000);
  await exited;
  clearTimeout(killer);
  ev.end();

  // Join with MCP server log.
  const log = readLog(logFile);
  const calls = log.filter((r) => r.ev === "call");
  const mcpStart = log.find((r) => r.ev === "start")?.t;
  const mcpInit = log.find((r) => r.ev === "initialize")?.t;
  for (let k = 0; k < turns.length; k++) {
    const T = turns[k];
    const end = T.tEnd ?? Infinity;
    T.mcpCalls = calls.filter((c) => c.t >= T.tSend && c.t <= end).map((c) => ({ t: c.t, tool: c.tool, args: c.args }));
  }
  const initT = turns[0]?.init;
  const out = { cell: CELL, initT, rep, tag, model: MODEL, config: CONFIG, batch: BATCH, effort: EFFORT, extra: EXTRA, env: ENV, args, t0, mcpStart, mcpInit, turns, stderr: stderr.slice(0, 2000) };
  fs.appendFileSync(path.join(RUNS, "results.jsonl"), JSON.stringify(out) + "\n");
  return out;
}

const fmt = (x) => (x == null || !isFinite(x) ? "-" : Math.round(x));
for (let r = 1; r <= REPS; r++) {
  const o = await runOnce(r);
  const [c, w, m] = o.turns;
  const line = [
    `${CELL} r${r}`,
    `cold: spawn->tok ${fmt(c?.firstToken - o.t0)} spawn->call ${fmt(c?.mcpCalls?.[0]?.t - o.t0)} end ${fmt(c?.tEnd - o.t0)}`,
    w ? `warm: tok ${fmt(w.firstToken - w.tSend)} call ${fmt(w.mcpCalls[0]?.t - w.tSend)} end ${fmt(w.tEnd - w.tSend)}` : "warm: -",
    m ? `multi: calls ${m.mcpCalls.map((x) => x.tool).join("+")} first ${fmt(m.mcpCalls[0]?.t - m.tSend)} end ${fmt(m.tEnd - m.tSend)} apicalls ${m.apiCalls.length}` : "multi: -",
  ].join(" | ");
  console.log(line);
  if (c?.result?.is_error || c?.timeout) {
    console.log("ERROR/timeout in cold turn; stderr:", o.stderr.slice(0, 500), JSON.stringify(c.result || {}).slice(0, 500));
    break;
  }
}
