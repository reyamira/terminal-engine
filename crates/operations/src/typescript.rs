//! Schema-derived bindings for one public operation surface.
//!
//! Successful payloads do not include transport response envelopes. Preserve
//! `bigint` values with a lossless JSON codec rather than `JSON.parse/stringify`.

use crate::contract::{Failure, TerminalContract};
use opcon::{Surface, TYPESCRIPT_JSON_VALUE, typescript_binding};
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

/// Generate the selected surface's argument/result map without writing files.
pub fn generate(surface: Surface) -> Result<String, Failure> {
    let registry =
        TerminalContract::try_registry().map_err(|error| Failure::from(error.clone()))?;
    let mut operations: Vec<Operation> = serde_json::from_value(registry.operations(surface))
        .map_err(|error| Failure::new("typescript", error))?;
    operations.sort_by(|left, right| left.tool.cmp(&right.tool));
    let mut source =
        String::from("// Generated terminal operation payloads. Use a lossless JSON codec.\n");
    source.push_str(TYPESCRIPT_JSON_VALUE);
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
    source.push_str("export type TerminalTool = keyof TerminalOperations;\nexport type TerminalArguments<T extends TerminalTool> = TerminalOperations[T][\"arguments\"];\nexport type TerminalResult<T extends TerminalTool> = TerminalOperations[T][\"result\"];\nexport type TerminalRequest<T extends TerminalTool = TerminalTool> = { [K in T]: { name: K; arguments: TerminalArguments<K> } }[T];\n");
    Ok(source)
}
