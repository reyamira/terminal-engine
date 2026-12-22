"""Extend only the test library's build-directory schema before dispatch generation."""
import json
from pathlib import Path
import sys

TYPE = "NextSdkRecord"
METHOD = "next_sdk_method"
FEATURE = "next-sdk"


def extend(schema):
    if TYPE in schema["types"] or any(m["name"] == METHOD for m in schema["methods"]):
        raise ValueError("the schema already has the test declarations")
    record = {"kind": "record", "feature": FEATURE, "fields": [{"name": "value", "type": "u32"}]}
    method = {"owner": None, "name": METHOD, "static": True, "args": [], "return": TYPE,
              "error": None, "feature": FEATURE}
    # Put them first. A client must find its declarations by name, not position.
    return {**schema, "features": [*schema["features"], FEATURE],
            "types": {TYPE: record, **schema["types"]}, "methods": [method, *schema["methods"]]}


def main():
    path = Path(sys.argv[1])
    path.write_text(json.dumps(extend(json.loads(path.read_text())), separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
