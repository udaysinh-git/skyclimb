// Stub stdio MCP server for latency tests. Hand-rolled JSON-RPC, no dependencies.
// Env: STUB_LOG (jsonl path), STUB_ACT_DELAY_MS (default 30), STUB_BATCH=1 to expose batch().
import fs from "node:fs";
import readline from "node:readline";

const LOG = process.env.STUB_LOG || null;
const DELAY = Number(process.env.STUB_ACT_DELAY_MS ?? 30);
const WITH_BATCH = process.env.STUB_BATCH === "1";
const now = () => performance.timeOrigin + performance.now();

function log(rec) {
  if (LOG) fs.appendFileSync(LOG, JSON.stringify({ t: now(), pid: process.pid, ...rec }) + "\n");
}
log({ ev: "start" });

// Fake Windows Settings window, ~120 lines.
function buildOutline() {
  const L = [];
  let n = 1;
  const e = (role, name, extra = "") => `e${n++} ${role} "${name}"${extra ? " " + extra : ""}`;
  L.push(`window "Settings" pid=4120 focused`);
  L.push(`  ${e("button", "Minimize")}`, `  ${e("button", "Maximize")}`, `  ${e("button", "Close")}`);
  L.push(`  ${e("edit", "Find a setting", 'value=""')}`);
  L.push(`  nav "Navigation"`);
  for (const s of ["Home", "System", "Bluetooth & devices", "Network & internet", "Personalization", "Apps", "Accounts", "Time & language", "Gaming", "Accessibility", "Privacy & security", "Windows Update"])
    L.push(`    ${e("listitem", s, s === "Personalization" ? "selected" : "")}`);
  L.push(`  pane "Personalization > Colors"`);
  L.push(`    ${e("text", "Colors")}`);
  L.push(`    ${e("image", "Theme preview")}`);
  L.push(`    group "Choose your mode"`);
  L.push(`      ${e("combobox", "Choose your mode", 'value="Light" options=[Light,Dark,Custom]')}`);
  L.push(`      ${e("text", "Change the colors that appear in Windows and your apps")}`);
  L.push(`    group "Dark mode"`);
  L.push(`      ${e("toggle", "Dark mode", "off")}`);
  L.push(`    group "Transparency effects"`);
  L.push(`      ${e("toggle", "Transparency effects", "on")}`);
  L.push(`      ${e("text", "Windows and surfaces appear translucent")}`);
  L.push(`    group "Accent color"`);
  L.push(`      ${e("combobox", "Accent color", 'value="Automatic" options=[Automatic,Manual]')}`);
  const colors = ["Yellow gold", "Gold", "Orange bright", "Orange dark", "Rust", "Pale rust", "Brick red", "Mod red", "Pale red", "Red", "Rose bright", "Rose", "Plum light", "Orchid light", "Blue", "Navy blue", "Purple shadow", "Purple shadow dark", "Iris pastel", "Violet red light", "Cool blue bright", "Seafoam", "Mint light", "Turf green", "Sport green", "Gray", "Gray brown", "Steel blue", "Metal blue", "Pale moss", "Moss brown", "Meadow green", "Green", "Overcast", "Storm", "Blue gray", "Gray dark", "Liddy green", "Sage", "Camouflage desert", "Camouflage", "Ink"];
  L.push(`      grid "Windows colors"`);
  for (const c of colors) L.push(`        ${e("radio", c, "unchecked")}`);
  L.push(`      ${e("button", "Custom colors: View colors")}`);
  L.push(`      ${e("toggle", "Show accent color on Start and taskbar", "off disabled")}`);
  L.push(`      ${e("toggle", "Show accent color on title bars and window borders", "off")}`);
  L.push(`    group "Related settings"`);
  for (const s of ["Contrast themes", "Color filters", "Background", "Themes", "Lock screen", "Touch keyboard", "Start", "Taskbar", "Fonts", "Device usage"])
    L.push(`      ${e("link", s)}`);
  L.push(`    group "Related support"`);
  for (const s of ["Help with Colors", "Changing taskbar color", "Changing window border color", "Get help", "Give feedback"])
    L.push(`      ${e("link", s)}`);
  L.push(`    group "Advanced"`);
  for (let i = 0; i < 14; i++) L.push(`      ${e("checkbox", ["High contrast cursor", "Animation effects", "Show scrollbars", "Dismiss notifications after 5s", "Text cursor indicator", "Mouse pointer trails", "Underline access keys", "Reduce motion", "Show desktop icons", "Snap windows", "Title bar shake", "Hover to focus", "Show seconds in clock", "Taskbar badges"][i], i % 3 ? "unchecked" : "checked")}`);
  L.push(`    group "Profile"`);
  for (const s of ["Account name", "Edit profile", "Sync settings", "Backup", "Restore defaults", "Import theme", "Export theme"])
    L.push(`      ${e("button", s)}`);
  L.push(`    statusbar "Changes are saved when you press Save"`);
  L.push(`    ${e("button", "Cancel")}`);
  L.push(`    ${e("button", "Save", "default")}`);
  return L.join("\n");
}
// Minimal state so a re-snapshot reflects earlier actions.
const LINES = buildOutline().split("\n");
const findLine = (ref) => LINES.findIndex((l) => l.trim().startsWith(ref + " "));
function apply(ref, op, value) {
  const i = findLine(ref);
  if (i < 0) return `error: no element ${ref}`;
  const before = LINES[i];
  let l = before;
  if (/ toggle /.test(l) && (op === "toggle" || op === "click")) l = / on( |$)/.test(l) ? l.replace(/ on( |$)/, " off$1") : l.replace(/ off( |$)/, " on$1");
  else if (/ (radio|checkbox) /.test(l)) l = / unchecked/.test(l) ? l.replace(" unchecked", " checked") : l.replace(" checked", " unchecked");
  else if (/ (combobox|edit) /.test(l) && value !== undefined) l = l.replace(/value="[^"]*"/, `value="${value}"`);
  LINES[i] = l;
  return [
    `ok ${op} ${ref}${value !== undefined ? " value=" + JSON.stringify(value) : ""}`,
    `- ${before.trim()}`,
    `+ ${l.trim()}`,
    `~ statusbar "Unsaved changes"`,
    `= focus ${ref}`,
    `= ${LINES.length - 2} lines unchanged`,
  ].join("\n");
}
const OUTLINE = () => LINES.join("\n");
const DIFF = apply;

const tools = [
  {
    name: "snapshot",
    description: "Text outline of the focused window. Each element has a ref like e12.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
  },
  {
    name: "act",
    description: "Act on an element ref. Returns a short text diff.",
    inputSchema: {
      type: "object",
      properties: {
        ref: { type: "string", description: "Element ref, e.g. e12" },
        op: { type: "string", enum: ["click", "toggle", "select", "type", "focus"] },
        value: { type: "string" },
      },
      required: ["ref", "op"],
      additionalProperties: false,
    },
  },
];
if (WITH_BATCH)
  tools.push({
    name: "batch",
    description: "Run several act steps in order in one call. Stops at the first failure. Returns the combined diff.",
    inputSchema: {
      type: "object",
      properties: {
        steps: {
          type: "array",
          items: {
            type: "object",
            properties: { ref: { type: "string" }, op: { type: "string", enum: ["click", "toggle", "select", "type", "focus"] }, value: { type: "string" } },
            required: ["ref", "op"],
          },
        },
      },
      required: ["steps"],
      additionalProperties: false,
    },
  });

const send = (msg) => process.stdout.write(JSON.stringify(msg) + "\n");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const text = (t) => ({ content: [{ type: "text", text: t }] });

async function handle(msg) {
  const { id, method, params } = msg;
  if (method === "initialize") {
    log({ ev: "initialize" });
    return send({ jsonrpc: "2.0", id, result: { protocolVersion: params?.protocolVersion || "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "skyclimb-stub", version: "0.0.1" } } });
  }
  if (method === "tools/list") {
    log({ ev: "tools/list" });
    return send({ jsonrpc: "2.0", id, result: { tools } });
  }
  if (method === "tools/call") {
    const name = params?.name;
    const args = params?.arguments || {};
    log({ ev: "call", tool: name, args });
    let result;
    if (name === "snapshot") result = text(OUTLINE());
    else if (name === "act") {
      await sleep(DELAY);
      result = text(DIFF(args.ref, args.op, args.value));
    } else if (name === "batch") {
      const steps = Array.isArray(args.steps) ? args.steps : [];
      await sleep(DELAY * steps.length);
      result = text(steps.map((s, i) => `step ${i + 1}: ` + DIFF(s.ref, s.op, s.value)).join("\n"));
    } else return send({ jsonrpc: "2.0", id, error: { code: -32602, message: "unknown tool" } });
    log({ ev: "done", tool: name });
    return send({ jsonrpc: "2.0", id, result });
  }
  if (method === "ping") return send({ jsonrpc: "2.0", id, result: {} });
  if (id !== undefined && method) return send({ jsonrpc: "2.0", id, error: { code: -32601, message: "method not found" } });
}

if (process.argv.includes("--print-outline")) {
  console.log(OUTLINE());
  process.exit(0);
}
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  if (!line.trim()) return;
  try {
    handle(JSON.parse(line));
  } catch (err) {
    log({ ev: "parse-error", err: String(err) });
  }
});
