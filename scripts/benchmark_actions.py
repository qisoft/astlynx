"""Parse one benchmark action before dispatch. Never infer or execute a partial action."""

import json
import os
import re
import tempfile
from pathlib import Path

FORMAT = (
    "Reply with exactly one JSON array per turn. Its first element is the action name. "
    "No prose, fences, objects, outer list or second action. "
    'Example final response for a lookup: ["done",["example.ts:7"]]. '
    'For a completed rename: ["done",[]].'
)

NATIVE_FORMAT = (
    "Reply with one JSON array only. "
    'Use ["preview",name,file] to inspect the plan, then ["apply"] only after approval.'
)


# Public drivers can define their own navigation and read signatures.
SIGNATURES = {
    "read": (str,),
    "edit": (str, int, str, str),
    "apply": (),
    "route": (),
    "find_references": (str, int, int),
    "go_to_definition": (str, int, int),
    **{
        op: (str,) for op in ("rg", "find_symbol", "definitions", "references", "callers", "impact")
    },
}


def reject_constant(_):
    raise ValueError("nonstandard JSON number")


def decode_action(raw):
    """Return (JSON value, fenced), accepting one optional BOM and Markdown wrapper."""
    text = raw.strip().removeprefix("\ufeff").strip()
    fenced = text.endswith("```")
    if fenced:
        text = text[:-3].strip()
        first, _, rest = text.partition("\n")
        if first.strip().lower() in ("```", "```json"):
            text = rest
    return json.loads(text, parse_constant=reject_constant), fenced


def valid_answer(answer):
    return isinstance(answer, list) and all(isinstance(item, str) for item in answer)


def shape_error(action, *, public):
    if not isinstance(action, list):
        return "expected_array"
    if not action:
        return "empty_array"
    op, *params = action
    if isinstance(op, list):
        return "nested_actions"
    if not isinstance(op, str) or not op:
        return "expected_action_name"
    if op == "done":
        if len(params) != 1 or not valid_answer(params[0]):
            return "expected_site_list"
    elif not public and op == "preview":
        if tuple(map(type, params)) not in ((str, str), (str, int, int)):
            return "invalid_arguments"
    elif not public and op in SIGNATURES and tuple(map(type, params)) != SIGNATURES[op]:
        return "invalid_arguments"
    return None


# Mask known credentials before cutting a UTF-8 prefix. This is best effort.
SECRET = re.compile(
    r"""(?ix)
    (?:authorization|api[_-]?key|token|password|secret)["']?\s*[:=]\s*
    (?:"(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?|(?:(?:bearer|basic)\s+)?[^\s"',}]+)
    |bearer\s+[^\s"',}]+
    |(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-)[\w.-]+
    |-----BEGIN\ [^-]*PRIVATE\ KEY-----[\s\S]*
    """
)
LOG_BYTES = 4096


def save_malformed(directory, raw, event):
    """Write a private sidecar. Diagnostic I/O must never change a score."""
    if not directory:
        return
    for name, value in os.environ.items():
        if value and name.endswith(("_KEY", "_TOKEN", "_PASSWORD", "_SECRET")):
            raw = raw.replace(value, "[REDACTED]")
    data = SECRET.sub("[REDACTED]", raw).encode()
    try:
        Path(directory).mkdir(parents=True, mode=0o700, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            dir=directory, prefix="action-", suffix=".txt", delete=False
        ) as file:
            file.write(data[:LOG_BYTES].decode(errors="ignore").encode())
        event.update(file=Path(file.name).name, truncated=len(data) > LOG_BYTES)
    except OSError as error:
        event["log_error"] = type(error).__name__


def parse_turn(raw, row, directory):
    """Record only safe diagnostics in JSONL, including for a later recovered turn."""
    event = {"turn": len(row["requests"]), "bytes": len(raw.encode())}
    if raw.lstrip().startswith("\ufeff"):
        row["bom_turns"] += 1
    try:
        action, fenced = decode_action(raw)
    except (ValueError, RecursionError) as error:
        event.update(stage="decode", cause="invalid_json")
        if isinstance(error, json.JSONDecodeError):
            event.update(line=error.lineno, column=error.colno)
            if error.msg == "Extra data":
                event["cause"] = "trailing_data"
    else:
        row["fenced_turns"] += int(fenced)
        cause = shape_error(action, public="repo" in row)
        if not cause:
            return action
        event.update(stage="shape", cause=cause)
    row["action_errors"].append(event)
    save_malformed(directory, raw, event)
    return None
