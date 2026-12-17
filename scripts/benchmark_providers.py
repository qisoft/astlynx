"""One text decision per request. No hosted tools, SDK retries or local agents."""

import http.client
import json
import math
import os

KEYS = {"codex": "OPENAI_API_KEY", "claude": "ANTHROPIC_API_KEY"}
METRICS = (
    "input_tokens",
    "output_tokens",
    "total_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "uncached_input_tokens",
    "reasoning_tokens",
    "cost_usd",
)


def complete_sum(values):
    return sum(values) if values and None not in values else None


def usage(provider, data, rates=None):
    """Normalize inclusive input. Missing counters must survive aggregation."""
    if not isinstance(data, dict):
        raise TypeError("expected a provider response object")
    raw = data.get("usage", {})
    if not isinstance(raw, dict):
        raise TypeError("invalid usage")
    details = raw.get("input_tokens_details", {})
    output_details = raw.get("output_tokens_details", {})
    if not isinstance(details, dict) or not isinstance(output_details, dict):
        raise TypeError("invalid input details")
    for counters in (raw, details, output_details):
        for key, value in counters.items():
            if (
                key.endswith("_tokens")
                and value is not None
                and (type(value) is not int or value < 0)
            ):
                raise ValueError("invalid token counter")
    inputs, outputs = raw.get("input_tokens"), raw.get("output_tokens")
    if provider == "claude":
        read = raw.get("cache_read_input_tokens")
        write = raw.get("cache_creation_input_tokens")
        inputs = complete_sum([inputs, read, write])
    else:
        read = details.get("cached_tokens")
        write = details.get("cache_write_tokens")

    uncached = inputs - read if None not in (inputs, read) else None
    if uncached is not None and uncached < (write or 0):
        raise ValueError("cache exceeds input")
    reasoning = output_details.get(
        "thinking_tokens" if provider == "claude" else "reasoning_tokens"
    )
    total = raw.get("total_tokens")
    if total is None:
        total = complete_sum([inputs, outputs])
    cost = raw.get("cost_usd")
    if cost is not None and (type(cost) not in (int, float) or not math.isfinite(cost) or cost < 0):
        raise ValueError("invalid usage cost")
    if cost is None and rates and None not in (inputs, outputs, read):
        # The standard OpenAI input rate includes uncached writes. Claude
        # reports writes separately. The user supplies effective rates.
        normal, cached, creation, generation = rates
        if write is not None or normal == creation:
            cost = (
                (inputs - read) * normal
                + read * cached
                + (write or 0) * (creation - normal)
                + outputs * generation
            ) / 1e6
    return dict(zip(METRICS, (inputs, outputs, total, read, write, uncached, reasoning, cost)))


def request(provider, model, messages):
    key = os.environ[KEYS[provider]]
    headers = {"Content-Type": "application/json"}
    if provider == "codex":
        host, path = "api.openai.com", "/v1/responses"
        headers["Authorization"] = "Bearer " + key
        body = {"model": model, "input": messages, "store": False, "max_output_tokens": 4096}
    else:
        host, path = "api.anthropic.com", "/v1/messages"
        headers.update({"x-api-key": key, "anthropic-version": "2023-06-01"})
        body = {"model": model, "messages": messages, "max_tokens": 4096}
    connection = http.client.HTTPSConnection(host, timeout=120)
    try:
        connection.request("POST", path, json.dumps(body), headers)
        response = connection.getresponse()
        if response.status != 200:
            # Never log headers, provider errors or prompt echoes.
            raise RuntimeError(f"provider HTTP {response.status}")
        return json.load(response)
    finally:
        connection.close()


class ProviderResponseError(ValueError):
    """Fixed diagnostic codes only. Never include provider text or raw payloads."""


def decision(provider, response):
    if response.get("error"):
        raise ProviderResponseError("provider_error")
    if provider == "codex":
        if response["status"] != "completed":
            raise ProviderResponseError("incomplete_response")
        messages = [item for item in response["output"] if item["type"] != "reasoning"]
        if len(messages) != 1 or messages[0]["type"] != "message":
            raise ProviderResponseError("unexpected_provider_output")
        if messages[0].get("status", "completed") != "completed":
            raise ProviderResponseError("incomplete_message")
        parts = messages[0]["content"]
        kind = "output_text"
    else:
        if response["stop_reason"] != "end_turn":
            raise ProviderResponseError("incomplete_response")
        parts = [
            part
            for part in response["content"]
            if part["type"] not in ("thinking", "redacted_thinking")
        ]
        kind = "text"
    if len(parts) != 1 or parts[0]["type"] != kind:
        raise ProviderResponseError("expected_one_provider_text_block")
    return parts[0]["text"]
