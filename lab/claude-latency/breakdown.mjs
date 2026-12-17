// Where the warm-turn time goes: send -> API stream open -> first token -> tool_use block -> MCP arrival.
import fs from "node:fs";
const rows = fs.readFileSync(new URL("./runs/results.jsonl", import.meta.url), "utf8").split("\n").filter(Boolean).map(JSON.parse);
const med = (a) => { const s = a.filter(Number.isFinite).sort((x, y) => x - y); return s.length ? Math.round(s[Math.floor((s.length - 1) / 2)]) : "-"; };
const by = {};
for (const r of rows) {
  const w = r.turns[1]; if (!w || w.timeout) continue;
  const a = w.apiCalls[0]; const call = w.mcpCalls[0]; if (!a || !call) continue;
  const tu = a.blocks.find((b) => b.type === "tool_use");
  const o = (by[r.cell] ||= { open: [], tok: [], blk: [], mcp: [], ttft: [], init: [], mcpUp: [] });
  o.open.push(a.tStart - w.tSend); o.tok.push(a.firstDelta - a.tStart);
  if (tu && tu.name.startsWith("mcp__sky")) { o.blk.push(tu.t - w.tSend); o.mcp.push(call.t - (a.tEnd ?? tu.t)); }
  o.init.push(r.initT - r.t0); o.mcpUp.push(r.mcpInit - r.t0);
}
console.log("| cell | spawn->init | spawn->MCP initialize | warm send->stream open | open->1st delta | send->tool_use block start | message end->MCP arrival |");
console.log("|---|---|---|---|---|---|---|");
for (const [c, o] of Object.entries(by)) console.log(`| ${c} | ${med(o.init)} | ${med(o.mcpUp)} | ${med(o.open)} | ${med(o.tok)} | ${med(o.blk)} | ${med(o.mcp)} |`);
