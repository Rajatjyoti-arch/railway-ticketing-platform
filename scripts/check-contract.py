#!/usr/bin/env python3
"""Check the documented Axum surface, wire field names and sample payloads offline."""

import json
import re
import sys
from datetime import date, datetime
from pathlib import Path
from uuid import UUID

root = Path(__file__).resolve().parents[1]
src = root / "crates/api/src"
spec = json.loads((root / "docs/openapi.json").read_text())
schemas = spec["components"]["schemas"]


def check(ok, message):
    if not ok:
        sys.exit(message)


def resolve(node):
    if "$ref" not in node:
        return node
    target = spec
    for part in node["$ref"].removeprefix("#/").split("/"):
        check(part in target, f"Unresolved reference {node['$ref']}")
        target = target[part]
    return target


def walk(value):
    if isinstance(value, dict):
        yield value
        value = list(value.values())
    if isinstance(value, list):
        for child in value:
            yield from walk(child)


# Handle Axum's chained post(handler).get(handler), including multiline routes.
methods = "get|post|delete|put|patch|options|head|trace"
live = set()
for file in src.rglob("*.rs"):
    if file.name == "demo.rs":
        continue
    source = file.read_text().split("#[cfg(test)]")[0]
    for path, body in re.findall(r'\.route\(\s*"([^"]+)",(.*?)(?=\.route\(|;|\n\})', source, re.S):
        handlers = re.findall(rf"\b({methods})\(", body)
        check(handlers, f"Unrecognized route syntax for {path}")
        live.update((path, m) for m in handlers)
documented = {(p, m) for p, item in spec["paths"].items() for m in item if m in methods.split("|")}
# Pages, and files for search engines, belong to the site and not to the API.
live -= {("/robots.txt", "get"), ("/sitemap.xml", "get"), ("/trains/{from}/{to}", "get")}
check(live == documented, f"Missing {live - documented}, extra {documented - live}")
for path, method in documented:
    route = spec["paths"][path]
    operation = route[method]
    params = route.get("parameters", []) + operation.get("parameters", [])
    ids = {resolve(p)["name"] for p in params if resolve(p)["in"] == "path"}
    check(ids == set(re.findall(r"{(\w+)}", path)), f"Wrong path parameters for {path}")
    if operation.get("security", spec["security"]):
        check("401" in operation["responses"], f"Missing authentication failure on {path}")

# Match serialized DTO names, including #[serde(rename = "...")] aliases.
for file, rust, model in (
    ("reservation", "HoldRequest", "HoldRequest"), ("reservation", "Booking", "Booking"),
    ("waitlist", "Entry", "WaitlistEntry"), ("admission", "Status", "QueueStatus"),
    ("admission", "Challenge", "Challenge"), ("search", "Journey", "Journey"),
    ("availability", "Count", "Availability"), ("payments", "Payment", "Payment"),
    ("http", "Notification", "Notification"),
):
    text = (src / f"{file}.rs").read_text()
    body = re.search(rf"struct {rust} \{{(.*?)\n\}}", text, re.S).group(1)
    fields = re.findall(r'(?:#\[serde\((.*?)\)\]\s*)?(?:pub )?(\w+): [^\n]+,', body, re.S)
    wire = {(re.findall(r'rename = "(\w+)"', attrs) or [field])[0] for attrs, field in fields}
    diff = wire ^ schemas[model]["properties"].keys()
    check(not diff, f"{model} wire fields differ: {diff}")

codes = set(re.findall(r'StatusCode::[A-Z_]+,\s*"(\w+)"', (src / "http.rs").read_text()))
check(codes == set(schemas["Error"]["properties"]["code"]["enum"]), "Error code enumeration drift")


# This dependency-free check covers shape, primitive types, enums, and bounds.
# Also use a full OpenAPI validator for specification changes.
def validate(schema, value, name):
    schema = resolve(schema)
    kind = {str: "string", bool: "boolean", int: "integer", list: "array",
            dict: "object", type(None): "null"}[type(value)]
    if "anyOf" in schema:
        options = [resolve(s) for s in schema["anyOf"] if resolve(s)["type"] == kind]
        check(len(options) == 1, f"Expected a single matching type at {name}")
        schema = options[0]
    allowed = schema["type"]
    check(kind in (allowed if isinstance(allowed, list) else [allowed]), f"Wrong type at {name}")
    check(value in schema.get("enum", [value]), f"Unknown value at {name}")
    if kind == "object":
        check(set(schema.get("required", [])) <= value.keys(), f"Missing field at {name}")
        for key, child in value.items():
            field = schema.get("properties", {}).get(key, schema.get("additionalProperties"))
            check(isinstance(field, dict), f"Unknown field at {name}.{key}")
            validate(field, child, f"{name}.{key}")
    elif kind == "array":
        check(len(value) <= schema.get("maxItems", len(value)), f"Too many items at {name}")
        for child in value:
            validate(schema["items"], child, name)
    elif kind == "integer":
        check(schema.get("minimum", value) <= value <= schema.get("maximum", value), f"Out of bounds at {name}")
    elif kind == "string":
        check(re.fullmatch(schema.get("pattern", r"(?s).*"), value), f"Invalid string at {name}")
        parser = {"date": date.fromisoformat, "date-time": datetime.fromisoformat, "uuid": UUID}
        if schema.get("format") in parser:
            parser[schema["format"]](value)


count = 0
for node in walk(spec):
    resolve(node)
    for example in node.get("examples", []):
        validate(node, example, "example")
        count += 1
    if "example" in node:
        validate(node["schema"], node["example"], node.get("name", "example"))
        if "x-event-data" in node:
            payload = node["example"].split("data: ", 1)[1]
            validate(node["x-event-data"], json.loads(payload), "queue event")
        count += 1
check(count > 0, "Missing contract examples")
print(f"OpenAPI matched {len(live)} operations and checked {count} examples")
