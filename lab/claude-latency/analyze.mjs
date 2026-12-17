// Summarise runs/results.jsonl into per-cell latency and token tables (markdown on stdout).
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DIR = path.dirname(fileURLToPath(import.meta.url));
const file = process.argv[2] || path.join(DIR, "runs", "results.jsonl");
const rows = fs.readFileSync(file, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));

const q = (a, p) => {
  const s = a.filter((x) => x != null && isFinite(x)).sort((x, y) => x - y);
  if (!s.length) return null;
  return s[Math.min(s.length - 1, Math.ceil(p * s.length) - 1)];
};
const stat = (a = []) => {
  const v = a.filter((x) => x != null && isFinite(x));
  if (!v.length) return "-";
  return `${Math.round(q(v, 0.5))} / ${Math.round(q(v, 0.95))} / ${Math.round(Math.min(...v))}`;
};
const ACTS = new Set(["act", "batch"]);
const promptTok = (u) => (u ? (u.input_tokens || 0) + (u.cache_creation_input_tokens || 0) + (u.cache_read_input_tokens || 0) : null);

const cells = {};
for (const r of rows) (cells[r.cell] ||= []).push(r);

const lat = [];
const tok = [];
const multi = [];
for (const [cell, rs] of Object.entries(cells)) {
  const m = {};
  const push = (k, v) => (m[k] ||= []).push(v);
  let models = new Set();
  let errors = 0;
  const shapes = {};
  for (const r of rs) {
    const [c, w, mu] = r.turns;
    if (!c || c.timeout || c.result?.is_error) { errors++; continue; }
    (c.result?.modelUsage || []).forEach((x) => models.add(x));
    push("spawnInit", r.initT - r.t0);
    push("spawnMcp", r.mcpStart - r.t0);
    push("coldMsgStart", c.apiCalls[0]?.tStart - r.t0);
    push("coldTok", c.firstToken - r.t0);
    push("coldCall", c.mcpCalls[0]?.t - r.t0);
    push("coldEnd", c.tEnd - r.t0);
    push("coldTokFromInit", c.firstToken - r.initT);
    const p0 = promptTok(c.apiCalls[0]?.usage);
    push("tokFirst", p0);
    push("tokCacheReadCold", c.apiCalls[0]?.usage?.cache_read_input_tokens);
    if (w && !w.timeout) {
      push("warmTok", w.firstToken - w.tSend);
      push("warmCall", w.mcpCalls[0]?.t - w.tSend);
      push("warmEnd", w.tEnd - w.tSend);
      push("warmMsgStart", w.apiCalls[0]?.tStart - w.tSend);
      const u = w.apiCalls[0]?.usage;
      push("warmPrompt", promptTok(u));
      push("warmCacheRead", u?.cache_read_input_tokens);
      push("warmCacheWrite", u?.cache_creation_input_tokens);
      push("warmUncached", u?.input_tokens);
      // Second API call of the warm turn: after the act result, i.e. the "tool result -> next model output" step.
      const a2 = w.apiCalls[1];
      if (a2 && w.mcpCalls[0]) push("warmResultToTok", a2.firstDelta - w.mcpCalls[0].t);
      for (const a of w.apiCalls) push("outTok", a.outUsage?.output_tokens), push("thinkTok", a.outUsage?.output_tokens_details?.thinking_tokens);
    }
    if (mu && !mu.timeout) {
      const acts = mu.mcpCalls.filter((x) => ACTS.has(x.tool));
      push("multiFirstAct", acts[0]?.t - mu.tSend);
      push("multiLastAct", acts.at(-1)?.t - mu.tSend);
      push("multiEnd", mu.tEnd - mu.tSend);
      push("multiApiCalls", mu.apiCalls.length);
      for (let i = 1; i < acts.length; i++) push("actGap", acts[i].t - acts[i - 1].t);
      const parallel = mu.apiCalls.some((a) => a.blocks.filter((b) => b.type === "tool_use").length > 1);
      const shape = mu.mcpCalls.map((x) => x.tool).join("+") + (parallel ? " (parallel)" : "");
      shapes[shape] = (shapes[shape] || 0) + 1;
      push("multiSteps", mu.mcpCalls.reduce((n, x) => n + (x.tool === "batch" ? x.args.steps?.length || 0 : x.tool === "act" ? 1 : 0), 0));
    }
  }
  const n = rs.length - errors;
  lat.push(`| ${cell} | ${[...models].join(",")} | ${n}${errors ? ` (+${errors} err)` : ""} | ${stat(m.spawnInit)} | ${stat(m.coldTok)} | ${stat(m.coldCall)} | ${stat(m.warmTok)} | ${stat(m.warmCall)} | ${stat(m.warmEnd)} | ${stat(m.warmResultToTok)} |`);
  tok.push(`| ${cell} | ${stat(m.tokFirst)} | ${stat(m.tokCacheReadCold)} | ${stat(m.warmPrompt)} | ${stat(m.warmCacheRead)} | ${stat(m.warmCacheWrite)} | ${stat(m.outTok)} | ${stat(m.thinkTok)} |`);
  multi.push(`| ${cell} | ${stat(m.multiFirstAct)} | ${stat(m.actGap)} | ${stat(m.multiLastAct)} | ${stat(m.multiEnd)} | ${stat(m.multiApiCalls)} | ${Object.entries(shapes).map(([k, v]) => `${v}x ${k}`).join("; ")} |`);
}
console.log("All values ms as p50 / p95 / min unless noted.\n");
console.log("## Single steps\n");
console.log("| cell | model | n | spawn->init | cold spawn->1st token | cold spawn->1st tool call | warm send->1st token | warm send->tool call | warm send->turn end | tool result->next token |");
console.log("|---|---|---|---|---|---|---|---|---|---|");
console.log(lat.join("\n"));
console.log("\n## Multi-step task\n");
console.log("| cell | send->1st act | gap between act calls | send->last act | send->turn end | API calls in turn | call pattern |");
console.log("|---|---|---|---|---|---|---|");
console.log(multi.join("\n"));
console.log("\n## Tokens (per API call)\n");
console.log("| cell | prompt tokens, 1st cold call | cache read on cold call | warm prompt tokens | warm cache read | warm cache write | output tokens/call | thinking tokens/call |");
console.log("|---|---|---|---|---|---|---|---|");
console.log(tok.join("\n"));
