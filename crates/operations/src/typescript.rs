//! Schema-derived bindings and contract checks for one public operation surface.
//!
//! Fetch the server's manifest, then call `verifyTerminalContract` before use.
//! CLI/socket bindings export `terminalCall`; MCP bindings export `terminalMcpCall`.
//! Pins detect drift, not authority. Preserve `bigint` payloads with a lossless JSON
//! codec, not `JSON.parse/stringify`. The helpers never encode operation payloads.

use crate::contract::Failure;
use opcon::{Manifest, Surface, TYPESCRIPT_JSON_VALUE, typescript_binding};
use serde::Deserialize;
use serde_json::Value;
use std::fmt::Write;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    tool: String,
    variant: String,
    description: String,
    input_schema: Value,
    output_schema: Value,
}

/// Generate terminal or persistent socket bindings without writing files.
pub fn generate(surface: Surface) -> Result<String, Failure> {
    generate_manifest(crate::projection::manifest(surface)?)
}

/// Generate bindings for the remote adapter rather than the local terminal.
#[cfg(feature = "remote")]
pub fn generate_remote(surface: Surface) -> Result<String, Failure> {
    generate_manifest(crate::remote::contract::RemoteContract::manifest(surface))
}

fn generate_manifest(manifest: Manifest) -> Result<String, Failure> {
    let surface = manifest.identity().surface;
    let identity = serde_json::to_string(&manifest.identity())
        .map_err(|error| Failure::new("typescript", error))?;
    let mut operations: Vec<Operation> = serde_json::from_value(Value::Array(manifest.operations))
        .map_err(|error| Failure::new("typescript", error))?;
    operations.sort_by(|left, right| left.tool.cmp(&right.tool));
    let mut source =
        String::from("// Generated terminal operation payloads. Use a lossless JSON codec.\n");
    source.push_str(TYPESCRIPT_JSON_VALUE);
    writeln!(
        source,
        "\nexport const terminalContract = {identity} as const;"
    )
    .expect("write to String");
    source.push_str(r#"export type TerminalContractIdentity = typeof terminalContract;
/** Accept an identity or manifest; reject drift before any operation is sent. */
export function verifyTerminalContract(actual: unknown): asserts actual is TerminalContractIdentity {
  const mismatch = () => { throw Object.assign(new Error("The operation contract does not match."), { code: "contract_mismatch" }); };
  if (actual === null || typeof actual !== "object") return mismatch();
  const value = actual as Record<string, unknown>;
  const expected: { version: number; surface: string | { named: string }; fingerprint: string } = terminalContract;
  const surface = value.surface;
  const sameSurface = typeof expected.surface === "string"
    ? surface === expected.surface
    : surface !== null && typeof surface === "object" && Object.keys(surface).length === 1
      && (surface as { named?: unknown }).named === expected.surface.named;
  if (value.version !== expected.version || value.fingerprint !== expected.fingerprint || !sameSurface) mismatch();
}
"#);
    let mut entries = String::new();
    for operation in operations {
        let arguments = format!("Terminal{}Arguments", operation.variant);
        let result = format!("Terminal{}Result", operation.variant);
        source.push_str("\n/**\n");
        for line in operation.description.replace("*/", "* /").lines() {
            writeln!(source, " * {line}").expect("write to String");
        }
        source.push_str(" */\n");
        source.push_str(&typescript_binding(&arguments, &operation.input_schema)?);
        source.push_str(&typescript_binding(&result, &operation.output_schema)?);
        writeln!(
            entries,
            "  {:?}: {{ arguments: {arguments}; result: {result} }};",
            operation.tool
        )
        .expect("write to String");
    }
    writeln!(
        source,
        "\nexport interface TerminalOperations {{\n{entries}}}"
    )
    .expect("write to String");
    source.push_str(
        r#"export type TerminalTool = keyof TerminalOperations;
export type TerminalArguments<T extends TerminalTool> = TerminalOperations[T]["arguments"];
export type TerminalResult<T extends TerminalTool> = TerminalOperations[T]["result"];
"#,
    );
    match surface {
        Surface::Cli => json_lines(&mut source),
        Surface::Named(name) if name == "socket" => json_lines(&mut source),
        Surface::Mcp => source.push_str(r#"export type TerminalRequest<T extends TerminalTool = TerminalTool> = { [K in T]: { name: K; arguments: TerminalArguments<K>; _meta?: { "io.github.reyamira.opcon/contract": TerminalContractIdentity } } }[T];
/** MCP tools/call params. Keep _meta outside arguments. */
export function terminalMcpCall<T extends TerminalTool>(name: T, args: TerminalArguments<T>) {
  return { name, arguments: args, _meta: { "io.github.reyamira.opcon/contract": terminalContract } };
}
"#),
        _ => {}
    }
    Ok(source)
}

fn json_lines(source: &mut String) {
    source.push_str(r#"export type TerminalRequest<T extends TerminalTool = TerminalTool> = { [K in T]: { tool: K; arguments: TerminalArguments<K>; contract?: TerminalContractIdentity } }[T];
/** JSON-line envelope. Do not put the pin inside arguments. */
export function terminalCall<T extends TerminalTool>(tool: T, args: TerminalArguments<T>) {
  return { tool, arguments: args, contract: terminalContract };
}
export type TerminalFailure = { code: string; message: string };
export type TerminalResponse<T extends TerminalTool> =
  | { ok: true; result: TerminalResult<T> }
  | { ok: false; error: TerminalFailure };
/** Decode the transport JSON with a lossless codec before calling this helper. */
export function terminalUnwrap<T extends TerminalTool>(response: TerminalResponse<T>): TerminalResult<T> {
  if (!response.ok) throw Object.assign(new Error(response.error.message), { code: response.error.code });
  return response.result;
}
"#);
}
