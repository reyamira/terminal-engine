mod delivery;
mod generated;
mod reconstruction;

use super::*;
use crate::{Frame, Session, SessionOptions};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn session(columns: u32, rows: u32) -> Session {
    Session::replay(SessionOptions {
        columns,
        rows,
        cell_width: 1,
        cell_height: 1,
        ..SessionOptions::default()
    })
    .unwrap()
}

// Deliberately reconstruct only from the wire representation. In particular,
// native RowId values are never inspected or interpreted by this consumer.
fn apply(previous: &mut Option<Value>, delta: FrameDelta<'_>) {
    apply_wire(previous, serde_json::to_value(delta).unwrap());
}

fn apply_wire(previous: &mut Option<Value>, delta: Value) {
    let mut rows = BTreeMap::new();
    if !delta["base"].is_null() {
        let old = previous.as_ref().expect("increment without a baseline");
        for row in old["lines"]
            .as_array()
            .unwrap()
            .iter()
            .chain(old["overscan_lines"].as_array().unwrap())
        {
            rows.insert(row["viewport_y"].as_i64().unwrap(), row.clone());
        }
    }
    let old_rows = rows.clone();
    let metadata = delta["metadata"].as_object().unwrap();
    let height = metadata["rows"].as_i64().unwrap();
    for change in delta["rows"].as_array().unwrap() {
        match change["kind"].as_str().unwrap() {
            "replace" => {
                let row = &change["row"];
                rows.insert(row["viewport_y"].as_i64().unwrap(), row.clone());
            }
            "reuse" => {
                let from = change["from_y"].as_i64().unwrap();
                let to = change["to_y"].as_i64().unwrap();
                let mut row = old_rows[&from].clone();
                row["viewport_y"] = json!(to);
                row["index"] = if (0..height).contains(&to) {
                    json!(to)
                } else {
                    Value::Null
                };
                rows.insert(to, row);
            }
            kind => panic!("unexpected row operation {kind}"),
        }
    }
    let above = metadata["overscan_above"].as_i64().unwrap();
    let below = metadata["overscan_below"].as_i64().unwrap();
    let mut frame = Value::Object(metadata.clone());
    frame["lines"] = Value::Array(
        (0..height)
            .map(|y| rows.remove(&y).expect("missing viewport row"))
            .collect(),
    );
    frame["overscan_lines"] = Value::Array(
        (-above..0)
            .chain(height..height + below)
            .map(|y| rows.remove(&y).expect("missing overscan row"))
            .collect(),
    );
    frame["placements"] = if delta["placements"].is_null() {
        previous.as_ref().unwrap()["placements"].clone()
    } else {
        delta["placements"].clone()
    };
    *previous = Some(frame);
}

fn assert_session_frame(session: &mut Session, reconstructed: &Option<Value>) {
    assert_eq!(
        reconstructed.as_ref().unwrap(),
        &serde_json::to_value(session.frame().unwrap()).unwrap()
    );
}
