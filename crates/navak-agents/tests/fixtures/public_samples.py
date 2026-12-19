"""Public data for the recorded protocol examples. No account or model calls."""

import hashlib
import json
import re

UUID = re.compile(r"\b[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}\b")
WIRE_ID = re.compile(r"\b(?:ses|prt|msg|req|toolu|srvtoolu|call)_[A-Za-z0-9]{10,}\b")
SAMPLE_UUID = re.compile(r"^(?:([a-f0-9])\1{7}-|[a-f0-9]0000000-0000-4000-8000-)", re.I)


def tag(value):
    # Independent recording runs can share history; references must still agree.
    return hashlib.sha256(value.encode()).hexdigest()[:12]


def public_text(value):
    def uuid(match):
        original = match.group()
        if SAMPLE_UUID.match(original):
            return original
        return "b0000000-0000-4000-8000-" + tag(original)

    def wire(match):
        original = match.group()
        return original.split("_", 1)[0] + "_fixture_" + tag(original)

    return WIRE_ID.sub(wire, UUID.sub(uuid, value))


def fixture_models():
    def model(name, default):
        return {
            "id": name, "model": name, "displayName": name.title(),
            "description": "A model used in the protocol test.",
            "hidden": False, "isDefault": default, "defaultReasoningEffort": "low",
            "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "Low"}],
        }
    return [model("fixture-small", True), model("fixture-large", False)]


def catalog(agent, obj):
    for field in ('account', 'daybreakEnabled', 'daybreakProgramPropagationEnrolled', 'activeFlags',
                  'remote_control_auto_enable', 'remote_control_auto_connect_default',
                  'remote_control_available', 'remote_control_auto_on_by_default', 'ide_rc_auto_enable_gate',
                  'feedback_mode', 'analytics_disabled', 'product_feedback_disabled', 'fast_mode_disabled_reason'):
        obj.pop(field, None)
    if 'rate_limit_info' in obj:
        week = {'utilization': 0.5, 'resetsAt': 1700604800}
        obj['rate_limit_info'] = {'status': 'allowed', 'rateLimitType': 'seven_day',
                                  'unifiedWindows': {'seven_day': dict(week)}, **week}
    if 'rateLimits' in obj:
        obj['rateLimits'] = {
            'limitId': 'codex', 'primary': {'windowDurationMins': 300, 'usedPercent': 25, 'resetsAt': 1700018000},
            'secondary': {'windowDurationMins': 10080, 'usedPercent': 50, 'resetsAt': 1700604800},
            'credits': None, 'planType': 'example',
        }
    if agent == "codex":
        entries = obj.get("data")
        if isinstance(entries, list) and any(
            isinstance(entry, dict) and "supportedReasoningEfforts" in entry for entry in entries
        ):
            obj["data"] = fixture_models()
    if agent == "claude":
        if obj.get("subtype") == "init":
            for key in ("slash_commands", "skills"):
                if key in obj:
                    obj[key] = ["sample-search", "sample-design"]
            if "terminal_slash_commands" in obj:
                obj["terminal_slash_commands"] = ["doctor", "color"]
            if "agents" in obj:
                obj["agents"] = ["sample-reader", "sample-writer"]
            if "plugins" in obj:
                obj["plugins"] = []
            if "mcp_servers" in obj:
                obj["mcp_servers"] = []
            if "memory_paths" in obj:
                obj["memory_paths"] = {}
        for key in ("agents", "commands", "models"):
            items = obj.get(key)
            if not isinstance(items, list) or not items or not isinstance(items[0], dict):
                continue
            if key == "models":
                obj[key] = [{"value": name, "resolvedModel": name, "displayName": name,
                             "description": "A sample model.", "supportsEffort": True,
                             "supportedEffortLevels": ["low", "high"]} for name in ("fixture-small", "fixture-large")]
            elif key == "agents":
                obj[key] = [{"name": name, "description": "A sample agent."}
                            for name in ("sample-reader", "sample-writer")]
            else:
                obj[key] = [{"name": name, "description": "A sample command.",
                             "argumentHint": "", "builtin": False}
                            for name in ("sample-search", "sample-design")]
    if agent == "acp":
        if "availableCommands" in obj:
            obj["availableCommands"] = [{"name": "sample", "description": "A sample command."}]
        for entry in obj.get("authMethods", []):
            entry["description"] = "Sign in for this test."
        for entry in obj.get("configOptions", []):
            if "description" in entry:
                entry["description"] = "Select an option."
            if entry.get("id") == "model":
                # The replay checks the default and the model selected by the recording script.
                choices = ["opencode/big-pickle", "opencode/deepseek-v4.1-flash-free"]
                entry["options"] = [{"value": name, "name": "Example " + str(i)}
                                    for i, name in enumerate(choices, 1)]
            else:
                for option in entry.get("options", []):
                    if "description" in option:
                        option["description"] = "A sample option."


def public_sample(agent, value, key=""):
    if isinstance(value, dict):
        obj = {public_text(k): public_sample(agent, v, k) for k, v in value.items()}
        catalog(agent, obj)
        return obj
    if isinstance(value, list):
        return [public_sample(agent, v, key) for v in value]
    if not isinstance(value, str):
        return value
    if key in {"nextCursor", "cursor", "backwardsCursor", "turnsBackwardsCursor", "itemsBackwardsCursor"} and value:
        return value if value.startswith("fixture-cursor-") else "fixture-cursor-" + tag(value)
    if key == "planType":
        return "example"
    if key == "installationId":
        return "redacted"
    if key == "thinking" and value:
        return "test"
    if key == "signature" and value:
        return "fixture-signature"
    return public_text(value)


def public_lines(agent, text):
    if agent == "claude":
        # Background tasks repeat their handles in notifications and output paths.
        handles = re.findall(r'"(?:run_id|task_id)"\s*:\s*"([-\w]+)"', text)
        for handle in sorted(set(handles), key=len, reverse=True):
            if not handle.isdecimal() and not handle.startswith("fixture-handle-"):
                text = re.sub(r"(?<![\w-])" + re.escape(handle) + r"(?![\w-])",
                              "fixture-handle-" + tag(handle), text)
    return "\n".join(json.dumps(public_sample(agent, json.loads(line)), ensure_ascii=False,
                                separators=(",", ":")) for line in text.splitlines() if line.strip())
