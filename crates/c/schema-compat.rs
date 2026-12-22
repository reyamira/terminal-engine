//! Exact positional layouts, with additive features, named types and methods.
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use serde_json::{Map, Value};

use super::{ENGINE_ERROR, INVALID_ARGUMENT, Result};

const SCHEMA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/schema.json"));
static RUNTIME: LazyLock<std::result::Result<Schema, String>> =
    LazyLock::new(|| Schema::parse(SCHEMA));

type Methods = HashMap<String, HashMap<String, Value>>;

struct Schema {
    features: HashSet<String>,
    types: Map<String, Value>,
    methods: Methods,
}

pub(super) fn validate(bytes: &[u8]) -> Result<()> {
    let expected = Schema::parse(bytes).map_err(|detail| (INVALID_ARGUMENT, detail))?;
    let runtime = RUNTIME.as_ref().map_err(|detail| {
        (
            ENGINE_ERROR,
            format!("invalid runtime SDK schema: {detail}"),
        )
    })?;

    for feature in &expected.features {
        if !runtime.features.contains(feature) {
            return Err((
                INVALID_ARGUMENT,
                format!("SDK removed a required feature: {feature}"),
            ));
        }
    }
    for (name, descriptor) in &expected.types {
        if runtime.types.get(name) != Some(descriptor) {
            return Err((INVALID_ARGUMENT, format!("incompatible SDK type: {name}")));
        }
    }
    for (owner, methods) in &expected.methods {
        for (name, descriptor) in methods {
            if runtime
                .methods
                .get(owner)
                .and_then(|methods| methods.get(name))
                != Some(descriptor)
            {
                let method = method_name(owner, name);
                return Err((
                    INVALID_ARGUMENT,
                    format!("incompatible SDK method: {method}"),
                ));
            }
        }
    }
    Ok(())
}

impl Schema {
    fn parse(bytes: &[u8]) -> std::result::Result<Self, String> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| format!("malformed SDK schema JSON: {error}"))?;
        let Value::Object(mut root) = value else {
            return Err("malformed SDK schema: root must be an object".into());
        };
        let Some(Value::Array(features)) = root.remove("features") else {
            return Err("malformed SDK schema: features must be an array".into());
        };
        let mut feature_names = HashSet::with_capacity(features.len());
        for feature in features {
            let Value::String(feature) = feature else {
                return Err("malformed SDK schema: features must contain strings".into());
            };
            if feature.is_empty() || !feature_names.insert(feature) {
                return Err("malformed SDK schema: empty or duplicate feature".into());
            }
        }
        let Some(Value::Object(types)) = root.remove("types") else {
            return Err("malformed SDK schema: types must be an object".into());
        };
        for (name, descriptor) in &types {
            if name.is_empty() {
                return Err("malformed SDK schema: empty type name".into());
            }
            validate_type(descriptor, &format!("type {name}"))?;
        }
        let Some(Value::Array(methods)) = root.remove("methods") else {
            return Err("malformed SDK schema: methods must be an array".into());
        };
        let mut indexed: Methods = HashMap::new();
        for (index, method) in methods.into_iter().enumerate() {
            let path = format!("method {index}");
            let owner = match method.get("owner") {
                Some(Value::Null) => "",
                Some(Value::String(owner)) if !owner.is_empty() => owner,
                _ => {
                    return Err(format!(
                        "malformed SDK schema: {path}.owner must be null or a nonempty string"
                    ));
                }
            };
            let name = required_string(&method, "name", &path)?;
            let label = method_name(owner, name);
            if !method.get("static").is_some_and(Value::is_boolean) {
                return Err(format!(
                    "malformed SDK schema: {label}.static must be a boolean"
                ));
            }
            validate_fields(&method, "args", &label)?;
            required_string(&method, "return", &label)?;
            required_string(&method, "feature", &label)?;
            match method.get("error") {
                Some(Value::Null) => {}
                Some(Value::String(error)) if !error.is_empty() => {}
                _ => {
                    return Err(format!(
                        "malformed SDK schema: {label}.error must be null or a nonempty string"
                    ));
                }
            }
            let methods = indexed.entry(owner.to_owned()).or_default();
            if methods.contains_key(name) {
                return Err(format!("malformed SDK schema: duplicate method: {label}"));
            }
            methods.insert(name.to_owned(), method);
        }
        Ok(Self {
            features: feature_names,
            types,
            methods: indexed,
        })
    }
}

fn required_string<'a>(
    value: &'a Value,
    key: &str,
    path: &str,
) -> std::result::Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("malformed SDK schema: {path}.{key} must be a nonempty string"))
}

fn validate_fields(value: &Value, key: &str, path: &str) -> std::result::Result<(), String> {
    let fields = value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("malformed SDK schema: {path}.{key} must be an array"))?;
    let mut names = HashSet::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let field_path = format!("{path}.{key}[{index}]");
        let name = required_string(field, "name", &field_path)?;
        required_string(field, "type", &field_path)?;
        if !names.insert(name) {
            return Err(format!(
                "malformed SDK schema: duplicate field: {path}.{name}"
            ));
        }
    }
    Ok(())
}

fn validate_type(value: &Value, path: &str) -> std::result::Result<(), String> {
    required_string(value, "feature", path)?;
    if value
        .get("non_exhaustive")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(format!(
            "malformed SDK schema: {path}.non_exhaustive must be a boolean"
        ));
    }
    match required_string(value, "kind", path)? {
        "object" => Ok(()),
        "record" => validate_fields(value, "fields", path),
        "enum" | "error" => {
            let variants = value
                .get("variants")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("malformed SDK schema: {path}.variants must be an array"))?;
            let mut names = HashSet::with_capacity(variants.len());
            for (index, variant) in variants.iter().enumerate() {
                let variant_path = format!("{path}.variants[{index}]");
                let name = required_string(variant, "name", &variant_path)?;
                validate_fields(variant, "fields", &variant_path)?;
                if !names.insert(name) {
                    return Err(format!(
                        "malformed SDK schema: duplicate variant: {path}.{name}"
                    ));
                }
            }
            Ok(())
        }
        kind => Err(format!(
            "malformed SDK schema: unknown type kind: {path}: {kind}"
        )),
    }
}

fn method_name(owner: &str, name: &str) -> String {
    if owner.is_empty() {
        name.to_owned()
    } else {
        format!("{owner}.{name}")
    }
}
