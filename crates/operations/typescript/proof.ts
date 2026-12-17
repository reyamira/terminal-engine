// Run from generated output beside local.ts, remote.ts, socket.ts and mcp.ts.
type ProcessResult = { status: number | null; stdout: string; stderr: string };
declare const require: (name: "node:child_process") => {
  spawnSync(binary: string, args: string[], options: { encoding: string; timeout: number; input?: string }): ProcessResult;
};
declare const process: { argv: string[] };
import { terminalCall, terminalUnwrap, verifyTerminalContract, terminalContract, TerminalResult, TerminalResponse } from "./local";
import { TerminalResult as RemoteResult, terminalCall as remoteCall } from "./remote";
import { TerminalResult as SocketResult, terminalCall as socketCall } from "./socket";
import { terminalMcpCall } from "./mcp";
import { decodeWire, encodeWire } from "./wire-codec";
import { proveWireContracts } from "./wire-proof";
const { spawnSync } = require("node:child_process");
function assert(value: unknown, message: string): asserts value { if (!value) throw new Error(message); }
proveWireContracts();

// These declarations prove that generated payloads expose actual structured fields.
function evidence(value: RemoteResult<"semantic_snapshot">): number | bigint {
  const update = value.semantic_update;
  const gap: boolean = update.timeline.gap;
  const commands = update.snapshot?.commands;
  void gap; void commands;
  return update.cursor.revision;
}
function socketDocument(value: SocketResult<"document_page">): string | undefined {
  return value.commands[0]?.reference.document;
}
void evidence; void socketDocument;
function workflowEvidence(value: TerminalResult<"workflow">): number | bigint | undefined {
  const diagnostic = value.steps[0]?.diagnostic?.code;
  const result = value.steps[0]?.result;
  void diagnostic;
  return result?.type === "input" ? result.receipt?.end : undefined;
}
void workflowEvidence;
const workflowSteps = [{
  id: "input", session: "00000000-0000-4000-8000-000000000001",
  action: { type: "input" as const, bytes: [10], guard: { frame: 42n } },
}];
const workflowCall = terminalCall("workflow", { steps: workflowSteps, timeout_ms: 1000 });
assert(workflowCall.arguments.steps[0]?.action.type === "input", "workflow action changed");
socketCall("workflow", { steps: workflowSteps });
terminalMcpCall("workflow", { steps: workflowSteps });
// @ts-expect-error Workflow input bytes must be integers, not text.
terminalCall("workflow", { steps: [{ ...workflowSteps[0], action: { type: "input", bytes: "text", guard: {} } }] });
const remoteWatch = remoteCall("semantic_watch", { since: { session: "session", revision: 42n, enabled: true } });
assert(remoteWatch.arguments.since?.revision === 42n, "bigint cursor was changed");
const socketPage = socketCall("document_page", { session: "latest", limit: 1, query: { exit: "failure" } });
assert(socketPage.arguments.query?.exit === "failure", "socket projection lost query");
const mcpPage = terminalMcpCall("document_page", { id: "latest", limit: 1 });
assert(mcpPage._meta["io.github.reyamira.opcon/contract"].surface === "mcp", "MCP pin missing");
// @ts-expect-error Document output requires an explicit boolean, not a string.
terminalCall("document_export", { output: "yes", max_bytes: 4096 });
// @ts-expect-error Semantic revisions must remain integer payloads.
remoteCall("semantic_watch", { since: { session: "x", revision: "wrong", enabled: true } });

const binary = process.argv[2];
const manifest = spawnSync(binary, ["manifest", "--surface", "cli"], { encoding: "utf8", timeout: 5000 });
assert(manifest.status === 0, manifest.stderr);
verifyTerminalContract(decodeWire(manifest.stdout));
let mismatch = false;
try { verifyTerminalContract({ ...terminalContract, fingerprint: "wrong" }); }
catch (error) { mismatch = error instanceof Error && "code" in error && error.code === "contract_mismatch"; }
assert(mismatch, "contract drift was accepted");

const calls = [
  terminalCall("spawn", { executable: "/bin/sh", args: ["-c", "printf ready; read -r line; printf '\\033]133;C\\007typed-document\\033]133;D;0\\007done'; read -r hold"] }),
  terminalCall("wait", { condition: { visible_text: "ready" }, timeout_ms: 3000 }),
  terminalCall("document_start", { capture_consent: true, max_commands: 4, max_bytes: 8192, max_output_bytes: 4096 }),
  terminalCall("send", { text: "go\n" }),
  terminalCall("wait", { condition: { visible_text: "done" }, timeout_ms: 3000 }),
  terminalCall("document_page", { limit: 1 }),
  terminalCall("document_export", { max_bytes: 8192 }),
  terminalCall("document_export", { output: true, max_bytes: 8192 }),
];
const execution = spawnSync(binary, ["--allow-control", "batch"], {
  input: calls.map(call => encodeWire(call)).join("\n") + "\n", encoding: "utf8", timeout: 5000,
});
assert(execution.status === 0, execution.stderr);
const results: unknown[] = execution.stdout.trim().split("\n").map((line: string) => decodeWire(line));
assert(results.length === calls.length, "missing operation response");
const rawSent = results[3];
assert(rawSent !== null && typeof rawSent === "object" && "ok" in rawSent && rawSent.ok === true && "result" in rawSent, "send failed");
const sent = rawSent.result;
assert(sent !== null && typeof sent === "object" && "receipt" in sent, "send omitted receipt");
const receipt = sent.receipt;
assert(receipt !== null && typeof receipt === "object" && "start" in receipt && "end" in receipt, "invalid receipt");
assert(receipt.start === 0 && receipt.end === 3, "real PTY admission receipt changed");
const rawPage = results[5];
assert(rawPage !== null && typeof rawPage === "object" && "ok" in rawPage && rawPage.ok === true && "result" in rawPage, "document page failed");
const page = rawPage.result;
assert(page !== null && typeof page === "object" && "commands" in page && Array.isArray(page.commands), "missing document commands");
const command: unknown = page.commands[0];
assert(command !== null && typeof command === "object" && "output" in command, "missing command output");
const output = command.output;
assert(output !== null && typeof output === "object" && "status" in output && output.status === "available" && "value" in output && output.value === "typed-document", "wrong captured output");
function exportResponse(value: unknown): TerminalResponse<"document_export"> {
  assert(value !== null && typeof value === "object" && "ok" in value && value.ok === true && "result" in value, "document export failed");
  const result = value.result;
  assert(result !== null && typeof result === "object" && "document_json" in result && typeof result.document_json === "string", "missing document JSON");
  return { ok: true, result: { document_json: result.document_json } };
}
const safe = terminalUnwrap<"document_export">(exportResponse(results[6]));
assert(!safe.document_json.includes("typed-document"), "metadata export disclosed output");
const disclosed = terminalUnwrap<"document_export">(exportResponse(results[7]));
assert(disclosed.document_json.includes("typed-document"), "explicit export omitted output");
let failure = false;
try { terminalUnwrap<"document_page">({ ok: false, error: { code: "permission_denied", message: "denied" } }); }
catch (error) { failure = error instanceof Error && "code" in error && error.code === "permission_denied"; }
assert(failure, "typed response lost native failure code");
console.log("generated TypeScript client and lossless wire contracts passed");
