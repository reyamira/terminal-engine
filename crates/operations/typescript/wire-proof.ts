import { terminalCall, TerminalResponse } from "./local";
import { terminalCall as remoteCall, TerminalResponse as RemoteResponse } from "./remote";
import { terminalCall as socketCall } from "./socket";
import { terminalMcpCall } from "./mcp";
import { decodeWire, encodeWire } from "./wire-codec";

function assert(value: unknown, message: string): asserts value {
  if (!value) throw new Error(message);
}
function object(value: unknown): Record<string, unknown> {
  assert(value !== null && typeof value === "object" && !Array.isArray(value), "expected a wire object");
  return value as Record<string, unknown>;
}
function rejects(action: () => unknown, message: string): void {
  let rejected = false;
  try { action(); } catch (error) { rejected = error instanceof RangeError || error instanceof TypeError || error instanceof SyntaxError; }
  assert(rejected, message);
}

export function proveWireContracts(): void {
  const session = "00000000-0000-4000-8000-000000000001";
  const boundaries = [9007199254740991n, 9007199254740992n, 9007199254740993n, -9223372036854775808n, 18446744073709551615n];
  for (const integer of boundaries) {
    assert(encodeWire(integer) === integer.toString(), "bigint became a string or rounded");
    const decoded = decodeWire(integer.toString());
    assert(decoded === (integer === 9007199254740991n ? Number(integer) : integer), "integer boundary changed");
    assert(encodeWire(decoded) === integer.toString(), "integer did not survive a wire roundtrip");
  }
  for (const unsafe of [2 ** 53, Number(9007199254740993n), Number(-9223372036854775808n), Number(18446744073709551615n), NaN, Infinity, -Infinity]) {
    rejects(() => encodeWire({ nested: [{ value: unsafe }] }), "unsafe Number reached the wire");
  }
  rejects(() => encodeWire(new Number(2 ** 53)), "boxed unsafe Number reached the wire");
  rejects(() => decodeWire("9.007199254740993e15"), "unsafe exponent token rounded silently");
  rejects(() => decodeWire("1e400"), "nonfinite token was accepted");
  rejects(() => decodeWire('{"cursor":18446744073709551615,}'), "invalid JSON was accepted");
  assert(decodeWire("0.125") === 0.125, "floating-point payload changed");

  const watch = remoteCall("semantic_watch", { since: { session, enabled: true, revision: 9007199254740993n } });
  const watched = object(object(decodeWire(encodeWire(watch))).arguments);
  assert(object(watched.since).revision === 9007199254740993n, "nested semantic cursor rounded");
  const sync = remoteCall("sync", { since: { session, sequence: 18446744073709551615n } });
  const synced = object(object(decodeWire(encodeWire(sync))).arguments);
  assert(object(synced.since).sequence === 18446744073709551615n, "nested sequence cursor rounded");

  const receipt = { session_id: session, start: 9007199254740992n, end: 18446744073709551615n };
  const sent: TerminalResponse<"send"> = { ok: true, result: { receipt, delivery: null, snapshot: null, failure: null } };
  const response = object(object(decodeWire(encodeWire(sent))).result);
  assert(object(response.receipt).start === 9007199254740992n, "receipt start rounded");
  assert(object(response.receipt).end === 18446744073709551615n, "receipt end rounded");
  const delivery = terminalCall("delivery", { receipt });
  const delivered = object(object(object(decodeWire(encodeWire(delivery))).arguments).receipt);
  assert(delivered.end === 18446744073709551615n, "receipt request rounded");

  const semantic: RemoteResponse<"semantic_snapshot"> = {
    ok: true,
    result: { semantic_update: {
      cursor: { session, enabled: true, revision: 18446744073709551615n },
      snapshot: null,
      timeline: { enabled: true, gap: false, entries: [], oldest_revision: 9007199254740991n, next_revision: 9007199254740993n },
    } },
  };
  const update = object(object(object(decodeWire(encodeWire(semantic))).result).semantic_update);
  assert(object(update.cursor).revision === 18446744073709551615n, "response cursor rounded");
  assert(object(update.timeline).oldest_revision === 9007199254740991, "safe integer did not remain Number");
  assert(object(update.timeline).next_revision === 9007199254740993n, "nested response revision rounded");

  const query = { after: { document: "document", sequence: 9007199254740993n } };
  const pageCalls = [terminalCall("document_page", { query }), socketCall("document_page", { query }), terminalMcpCall("document_page", { query })];
  for (const call of pageCalls) {
    const args = object(object(decodeWire(encodeWire(call))).arguments);
    assert(object(object(args.query).after).sequence === 9007199254740993n, "projected document cursor rounded");
  }
  const nested = decodeWire('{"text":"9007199254740993 \\\" \\n \\u263a","values":[null,true,18446744073709551615],"__proto__":{"safe":true}}');
  assert(object(nested).text === '9007199254740993 " \n ☺', "string escapes changed");
  assert(Array.isArray(object(nested).values) && (object(nested).values as unknown[])[2] === 18446744073709551615n, "array integer rounded");
  assert(Object.getPrototypeOf(nested) === Object.prototype && Object.hasOwnProperty.call(nested, "__proto__"), "JSON object semantics changed");
}
