/**
 * JSON transport for generated operation calls and responses.
 * Use encodeWire(terminalCall(...)) and decodeWire(line) before terminalUnwrap.
 * Requires JSON.parse reviver context.source and JSON.rawJSON (for example Node 22+).
 * Integer tokens decode to Number when safe, otherwise bigint. Floating-point
 * tokens use finite Number; unsafe integral floating-point tokens are rejected.
 * This codec does not validate an operation schema or its integer range.
 */
type SourceContext = { source?: string };
type Reviver = (key: string, value: unknown, context?: SourceContext) => unknown;
const parse = JSON.parse as (text: string, reviver: Reviver) => unknown;
const rawJSON = (JSON as JSON & { rawJSON?: (text: string) => unknown }).rawJSON;
let sourceSupported = false;
parse("0", (_key, value, context) => {
  sourceSupported = context?.source === "0";
  return value;
});

function requireLosslessJSON(): void {
  if (!sourceSupported || !rawJSON) {
    throw new Error("Lossless wire JSON requires JSON.parse context.source and JSON.rawJSON. Use Node 22+ or a compatible runtime.");
  }
}

/** Decode untrusted JSON without asserting that it matches a generated type. */
export function decodeWire(text: string): unknown {
  requireLosslessJSON();
  return parse(text, (_key, value, context) => {
    if (typeof value !== "number") return value;
    const source = context!.source!;
    if (/^-?\d+$/.test(source)) {
      return Number.isSafeInteger(value) ? value : BigInt(source);
    }
    if (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value))) {
      throw new RangeError("Use an integer JSON token for integers outside the safe Number range.");
    }
    return value;
  });
}

/** Encode bigint as JSON numbers, never strings. Reject already-rounded Number input. */
export function encodeWire(value: unknown): string {
  requireLosslessJSON();
  const text = JSON.stringify(value, (_key, item: unknown) => {
    if (typeof item === "bigint") return rawJSON!(item.toString());
    if (typeof item === "number" &&
        (!Number.isFinite(item) || (Number.isInteger(item) && !Number.isSafeInteger(item)))) {
      throw new RangeError("Wire numbers must be finite; use bigint for integers outside the safe Number range.");
    }
    if (item instanceof Number || typeof item === "function" || typeof item === "symbol") {
      throw new TypeError("Wire values must be JSON data, with primitive numbers or bigint.");
    }
    return item;
  });
  if (text === undefined) throw new TypeError("A wire message must contain a JSON value.");
  return text;
}
