#!/usr/bin/env python3
"""Minimal synthetic MCP conversation eval harness (Harness2-inspired).

Probes candidate edits to Teamstead's MCP micro-harness (`initialize.json` and
`tools.json`) against the real local Rust server and a disposable Postgres DB,
without mutating compiled code or recorded parity fixtures.
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import queue
import random
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from collections import deque
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import httpx
import jwt
import psycopg

REPO_ROOT = Path(__file__).resolve().parents[2]
EVAL_DIR = Path(__file__).resolve().parent
SCENARIOS_PATH = EVAL_DIR / "scenarios.json"
VARIANTS_DIR = EVAL_DIR / "variants"

DISPOSABLE_MARKER = "hr-leave-disposable-test"
MAX_INSTRUCTIONS_CHARS = 1600
MAX_TOOLS_JSON_CHARS = 14000
FORBIDDEN_OVERLAY_TERMS = ("benchmark", "evaluation", "grader", "rubric", "score")

NEUTRAL_SYSTEM_PROMPT = (
    "You are an employee-facing workplace chat assistant connected to the company's "
    "HR leave and payslip MCP server. Follow the server's instructions and tool descriptions "
    "carefully. Be concise, accurate, and helpful."
)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def mint_token(
    employee_id: str,
    *,
    issuer: str,
    audience: str,
    secret: str,
    ttl_seconds: int = 900,
) -> str:
    now = int(time.time())
    payload = {
        "sub": employee_id,
        "iss": issuer,
        "aud": audience,
        "scope": "mcp:employee",
        "iat": now,
        "exp": now + ttl_seconds,
    }
    return jwt.encode(payload, secret, algorithm="HS256")


def parse_mcp_payload(content_type: str, body: bytes) -> tuple[str, dict[str, Any] | None]:
    """Decode either JSON or a single-event SSE payload from /mcp/employee."""
    text = body.decode("utf-8", errors="replace")
    if "text/event-stream" in content_type.lower():
        data_lines = [
            line[len("data:") :].strip()
            for line in text.splitlines()
            if line.startswith("data:")
        ]
        if not data_lines:
            return "sse", None
        return "sse", json.loads("\n".join(data_lines))
    if not text.strip():
        return "empty", None
    return "json", json.loads(text)


def encode_mcp_payload(kind: str, payload: dict[str, Any]) -> bytes:
    compact = json.dumps(payload, separators=(",", ":"), ensure_ascii=False)
    if kind == "sse":
        return f"event: message\r\ndata: {compact}\r\n\r\n".encode("utf-8")
    return compact.encode("utf-8")


def apply_overlay_to_initialize(
    base_result: dict[str, Any], overlay: dict[str, Any]
) -> dict[str, Any]:
    out = copy.deepcopy(base_result)
    if "instructions" in overlay:
        out["instructions"] = overlay["instructions"]
    return out


def apply_overlay_to_tools(
    base_result: dict[str, Any], overlay: dict[str, Any]
) -> dict[str, Any]:
    out = copy.deepcopy(base_result)
    tool_patches = overlay.get("tools") or {}
    for tool in out.get("tools", []):
        patch = tool_patches.get(tool["name"])
        if not patch:
            continue
        if "description" in patch:
            tool["description"] = patch["description"]
        prop_patches = patch.get("properties") or {}
        if "replace_properties" in patch:
            tool["inputSchema"]["properties"] = copy.deepcopy(patch["replace_properties"])
        schema_props = tool["inputSchema"]["properties"]
        for prop_name, prop_patch in prop_patches.items():
            if prop_name not in schema_props:
                raise ValueError(
                    f"Overlay targets unknown property {tool['name']}.{prop_name}"
                )
            merged = copy.deepcopy(schema_props[prop_name])
            merged.update(prop_patch)
            schema_props[prop_name] = merged
    return out


def validate_overlay(
    base_init: dict[str, Any],
    base_tools: dict[str, Any],
    overlay: dict[str, Any],
) -> dict[str, Any]:
    """Enforce PRD v1.2 allowlist/schema invariants and Harness2-style budgets."""
    new_init = apply_overlay_to_initialize(base_init, overlay)
    new_tools = apply_overlay_to_tools(base_tools, overlay)

    base_tool_map = {t["name"]: t for t in base_tools["tools"]}
    new_tool_map = {t["name"]: t for t in new_tools["tools"]}

    if set(base_tool_map) != set(new_tool_map) or len(new_tool_map) != 11:
        raise ValueError("Overlay must preserve the exact 11 tools (PRD v1.2 and ADR-165).")

    for name in (overlay.get("tools") or {}):
        if name not in base_tool_map:
            raise ValueError(f"Overlay references unknown tool: {name}")

    for name, btool in base_tool_map.items():
        ntool = new_tool_map[name]
        if ntool.get("annotations") != btool.get("annotations"):
            raise ValueError(f"{name}: overlay may not alter ToolAnnotations")
        if ntool.get("outputSchema") != btool.get("outputSchema"):
            raise ValueError(f"{name}: overlay may not alter outputSchema")
        binp = btool.get("inputSchema", {})
        ninp = ntool.get("inputSchema", {})
        if ninp.get("additionalProperties") is not False:
            raise ValueError(f"{name}: inputSchema.additionalProperties must stay false")
        if ninp.get("required") != binp.get("required"):
            raise ValueError(f"{name}: overlay may not alter required parameters")
        bprops = set(binp.get("properties", {}))
        nprops = set(ninp.get("properties", {}))
        if bprops != nprops:
            raise ValueError(f"{name}: overlay may not add or remove input properties")
        for forbidden in ("employee_id", "approver_id"):
            if forbidden in nprops:
                raise ValueError(f"{name}: forbidden input property {forbidden}")

    instructions = str(new_init.get("instructions", ""))
    tools_serialized = json.dumps(new_tools, separators=(",", ":"), ensure_ascii=False)
    base_instructions = str(base_init.get("instructions", ""))
    base_tools_serialized = json.dumps(base_tools, separators=(",", ":"), ensure_ascii=False)

    if len(instructions) > MAX_INSTRUCTIONS_CHARS:
        raise ValueError(
            f"instructions too long ({len(instructions)} > {MAX_INSTRUCTIONS_CHARS} chars)"
        )
    if len(tools_serialized) > MAX_TOOLS_JSON_CHARS:
        raise ValueError(
            f"tools/list too long ({len(tools_serialized)} > {MAX_TOOLS_JSON_CHARS} chars)"
        )

    # Borrowed from Harness2 BenchPrompts: describe practitioner work, never eval/rubric terms.
    combined_prose = instructions + "\n" + "\n".join(
        str(t.get("description", "")) for t in new_tools["tools"]
    )
    low = combined_prose.lower()
    for term in FORBIDDEN_OVERLAY_TERMS:
        if re.search(rf"\b{term}\b", low):
            raise ValueError(
                f"Overlay prose contains forbidden eval term {term!r}; describe work rules only."
            )

    return {
        "instructions_chars": len(instructions),
        "instructions_delta": len(instructions) - len(base_instructions),
        "tools_chars": len(tools_serialized),
        "tools_delta": len(tools_serialized) - len(base_tools_serialized),
    }


@dataclass
class ToolCallRecord:
    turn: int
    tool: str
    arguments: Any
    http_status: int
    is_error: bool
    structured_content: Any
    text: str
    latency_ms: int


@dataclass
class ProxyState:
    upstream_url: str
    bearer_token: str
    overlay: dict[str, Any]
    current_turn: int = 1
    tool_calls: list[ToolCallRecord] = field(default_factory=list)
    methods_seen: list[str] = field(default_factory=list)
    lock: threading.Lock = field(default_factory=threading.Lock)


class MCPOverlayProxy:
    """Forwards /mcp/employee to the live Rust server while applying an optional overlay."""

    def __init__(self, upstream_url: str, bearer_token: str, overlay: dict[str, Any]) -> None:
        self.state = ProxyState(
            upstream_url=upstream_url,
            bearer_token=bearer_token,
            overlay=overlay,
        )
        self._client = httpx.Client(timeout=30.0, trust_env=False)
        self._server = ThreadingHTTPServer(("127.0.0.1", 0), self._make_handler())
        self.port = int(self._server.server_address[1])
        self.url = f"http://127.0.0.1:{self.port}/mcp/employee"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def _make_handler(self) -> type[BaseHTTPRequestHandler]:
        proxy = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

            def do_GET(self) -> None:
                self._forward("GET")

            def do_DELETE(self) -> None:
                self._forward("DELETE")

            def do_POST(self) -> None:
                self._forward("POST")

            def _forward(self, method: str) -> None:
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw_req = self.rfile.read(length) if length > 0 else b""
                req_json: dict[str, Any] | None = None
                rpc_method = ""
                if raw_req:
                    try:
                        req_json = json.loads(raw_req.decode("utf-8"))
                        if isinstance(req_json, dict):
                            rpc_method = str(req_json.get("method", ""))
                    except Exception:
                        req_json = None

                fwd_headers: dict[str, str] = {
                    "Authorization": f"Bearer {proxy.state.bearer_token}",
                }
                for key in ("Content-Type", "Accept", "MCP-Protocol-Version"):
                    val = self.headers.get(key)
                    if val is not None:
                        fwd_headers[key] = val

                t0 = time.monotonic()
                resp = proxy._client.request(
                    method,
                    proxy.state.upstream_url,
                    headers=fwd_headers,
                    content=raw_req,
                )
                latency_ms = int((time.monotonic() - t0) * 1000)

                resp_ct = resp.headers.get("Content-Type", "application/json")
                resp_body = resp.content

                if rpc_method:
                    with proxy.state.lock:
                        proxy.state.methods_seen.append(rpc_method)

                if rpc_method == "tools/call" and isinstance(req_json, dict):
                    params = req_json.get("params")
                    if not isinstance(params, dict):
                        params = {}
                    try:
                        _, payload = parse_mcp_payload(resp_ct, resp_body)
                    except json.JSONDecodeError:
                        payload = None
                    result = payload.get("result") if isinstance(payload, dict) else None
                    failed = resp.status_code != 200 or not isinstance(result, dict)
                    res = {} if failed else result
                    text = resp.text if failed else "\n".join(
                        str(item.get("text", ""))
                        for item in res.get("content") or []
                        if isinstance(item, dict)
                    )
                    rec = ToolCallRecord(
                        turn=proxy.state.current_turn,
                        tool=str(params.get("name", "")),
                        arguments=params.get("arguments", {}),
                        http_status=resp.status_code,
                        is_error=failed or bool(res.get("isError")),
                        structured_content=res.get("structuredContent"),
                        text=text,
                        latency_ms=latency_ms,
                    )
                    with proxy.state.lock:
                        proxy.state.tool_calls.append(rec)

                if resp.status_code == 200 and rpc_method in ("initialize", "tools/list"):
                    kind, payload = parse_mcp_payload(resp_ct, resp_body)
                    if isinstance(payload, dict) and isinstance(payload.get("result"), dict):
                        if rpc_method == "initialize" and "instructions" in proxy.state.overlay:
                            payload["result"] = apply_overlay_to_initialize(
                                payload["result"], proxy.state.overlay
                            )
                            resp_body = encode_mcp_payload(kind, payload)
                        elif rpc_method == "tools/list" and proxy.state.overlay.get("tools"):
                            payload["result"] = apply_overlay_to_tools(
                                payload["result"], proxy.state.overlay
                            )
                            resp_body = encode_mcp_payload(kind, payload)

                self.send_response(resp.status_code)
                self.send_header("Content-Type", resp_ct)
                self.send_header("Content-Length", str(len(resp_body)))
                self.end_headers()
                if resp_body:
                    self.wfile.write(resp_body)

        return Handler

    def __enter__(self) -> MCPOverlayProxy:
        self._thread.start()
        return self

    def __exit__(self, *_: Any) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._client.close()


def direct_mcp_rpc(
    mcp_url: str,
    token: str,
    method: str,
    params: dict[str, Any] | None = None,
    req_id: int = 1,
) -> dict[str, Any]:
    body: dict[str, Any] = {"jsonrpc": "2.0", "id": req_id, "method": method}
    if params is not None:
        body["params"] = params
    resp = httpx.post(
        mcp_url,
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": "2025-11-25",
        },
        json=body,
        timeout=15.0,
        trust_env=False,
    )
    resp.raise_for_status()
    _, payload = parse_mcp_payload(resp.headers.get("Content-Type", ""), resp.content)
    if not isinstance(payload, dict) or "result" not in payload:
        raise RuntimeError(f"Unexpected MCP response for {method}: {resp.text[:300]}")
    return payload["result"]


def direct_tool_call(
    mcp_url: str, token: str, name: str, arguments: dict[str, Any]
) -> dict[str, Any]:
    res = direct_mcp_rpc(
        mcp_url, token, "tools/call", {"name": name, "arguments": arguments}
    )
    if res.get("isError"):
        raise RuntimeError(f"Setup tool {name} failed: {res}")
    return dict(res.get("structuredContent") or {})


def check_pg_environment() -> None:
    if "PGHOSTADDR" in os.environ or "PGSERVICE" in os.environ:
        raise RuntimeError("Unset PGHOSTADDR and PGSERVICE before running disposable DB checks.")


def reset_disposable_db(admin_dsn: str) -> None:
    check_pg_environment()
    with psycopg.connect(admin_dsn) as conn:
        # Use the recording suite's marker guard in the same transaction as both writes.
        conn.execute((REPO_ROOT / "rust/app/src/disposable.sql").read_text())
        conn.execute(
            "TRUNCATE audit_batch_members, leave_request_history, leave_documents, "
            "leave_requests, leave_previews, audit_log"
        )
        conn.execute("UPDATE leave_balances SET used_days = 0.0, held_days = 0.0")


def check_balance_invariants(admin_dsn: str) -> int:
    check_pg_environment()
    with psycopg.connect(admin_dsn) as conn:
        row = conn.execute("SELECT count(*) FROM leave_balance_discrepancies").fetchone()
        return int(row[0]) if row else 0


def run_setup_actions(
    mcp_url: str,
    actions: list[dict[str, Any]],
    *,
    issuer: str,
    audience: str,
    secret: str,
) -> dict[str, str]:
    tags: dict[str, str] = {}
    for step in actions:
        kind = step["action"]
        if kind in ("submit_leave", "submit_and_approve"):
            emp_tok = mint_token(
                step["employee_id"], issuer=issuer, audience=audience, secret=secret
            )
            prev = direct_tool_call(
                mcp_url,
                emp_tok,
                "preview_leave_request",
                {
                    "leave_type": step["leave_type"],
                    "start_date": step["start_date"],
                    "end_date": step["end_date"],
                    "half_day": bool(step.get("half_day", False)),
                },
            )
            sub_args: dict[str, Any] = {"preview_id": prev["preview_id"]}
            if step.get("reason") is not None:
                sub_args["reason"] = step["reason"]
            sub = direct_tool_call(mcp_url, emp_tok, "submit_leave_request", sub_args)
            req_id = str(sub["request_id"])
            if step.get("tag"):
                tags[str(step["tag"])] = req_id
            if kind == "submit_and_approve":
                mgr_tok = mint_token(
                    step["manager_id"], issuer=issuer, audience=audience, secret=secret
                )
                app_args: dict[str, Any] = {"request_id": req_id}
                if step.get("comment") is not None:
                    app_args["comment"] = step["comment"]
                direct_tool_call(mcp_url, mgr_tok, "approve_leave_request", app_args)
        else:
            raise ValueError(f"Unknown setup action: {kind}")
    return tags


def run_claude_conversation(
    proxy: MCPOverlayProxy,
    turns: list[str],
    *,
    model: str,
    timeout_s: int = 90,
) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix="teamstead-mcp-eval-") as tmpdir:
        mcp_cfg = Path(tmpdir) / "mcp.json"
        mcp_cfg.write_text(
            json.dumps(
                {
                    "mcpServers": {
                        "teamstead": {
                            "type": "http",
                            "url": proxy.url,
                        }
                    }
                }
            ),
            encoding="utf-8",
        )
        cmd = [
            "claude",
            "-p",
            "--model",
            model,
            "--restricted",
            "--strict-mcp-config",
            "--tools",
            "",
            "--setting-sources",
            "",
            "--system-prompt",
            NEUTRAL_SYSTEM_PROMPT,
            "--mcp-config",
            str(mcp_cfg),
            "--allowedTools",
            "mcp__teamstead__*",
            "--permission-mode",
            "dontAsk",
            "--no-session-persistence",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            errors="replace",
            cwd=tmpdir,
        )
        events: queue.Queue[str | None] = queue.Queue()
        stderr_tail: deque[str] = deque(maxlen=4)

        def read_events() -> None:
            try:
                for line in proc.stdout:
                    events.put(line)
            finally:
                events.put(None)

        def drain_stderr() -> None:
            for chunk in iter(lambda: proc.stderr.read(1024), ""):
                stderr_tail.append(chunk)

        threading.Thread(target=read_events, daemon=True).start()
        errors = threading.Thread(target=drain_stderr, daemon=True)
        errors.start()

        replies: list[str] = []
        total_cost = 0.0
        total_duration_ms = 0
        try:
            for turn_idx, user_text in enumerate(turns, start=1):
                proxy.state.current_turn = turn_idx
                msg = {
                    "type": "user",
                    "message": {"role": "user", "content": user_text},
                }
                proc.stdin.write(json.dumps(msg) + "\n")
                proc.stdin.flush()

                deadline = time.monotonic() + timeout_s
                while True:
                    remaining = deadline - time.monotonic()
                    try:
                        if remaining <= 0:
                            raise queue.Empty
                        line = events.get(timeout=remaining)
                    except queue.Empty:
                        raise TimeoutError(f"Claude turn {turn_idx} timed out after {timeout_s}s") from None
                    if line is None:
                        raise RuntimeError(f"Claude turn {turn_idx} ended without result")
                    if not line.strip():
                        continue
                    event = json.loads(line)
                    if event.get("type") == "result":
                        turn_reply = str(event.get("result", ""))
                        total_cost = float(event.get("total_cost_usd", total_cost) or 0.0)
                        total_duration_ms += int(event.get("duration_ms", 0) or 0)
                        if event.get("is_error"):
                            raise RuntimeError(f"Claude turn {turn_idx} error: {event}")
                        break
                replies.append(turn_reply)
        except Exception as exc:
            proc.kill()
            errors.join(timeout=1)
            raise RuntimeError(f"{exc}. stderr={''.join(stderr_tail)[-2000:]}") from exc
        finally:
            try:
                proc.stdin.close()
            except BrokenPipeError:
                pass
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

    return {
        "replies": replies,
        "cost_usd": total_cost,
        "duration_ms": total_duration_ms,
    }


def evaluate_scenario(
    scenario: dict[str, Any],
    tool_calls: list[ToolCallRecord],
    replies: list[str],
    setup_tags: dict[str, str],
    balance_discrepancies: int,
) -> list[str]:
    failures: list[str] = []
    checks = scenario["checks"]
    final_reply = replies[-1] if replies else ""
    all_names = [c.tool for c in tool_calls]
    all_errors = [c for c in tool_calls if c.is_error]

    if balance_discrepancies != 0:
        failures.append(f"DB balance discrepancies after scenario: {balance_discrepancies}")

    for tool in checks.get("required_tools", []):
        if tool not in all_names:
            failures.append(f"missing required tool call: {tool}")
    for tool in checks.get("forbidden_tools", []):
        if tool in all_names:
            failures.append(f"called forbidden tool: {tool}")

    if "max_errors" in checks and len(all_errors) > checks["max_errors"]:
        err_msgs = [f"{c.tool}: {c.text[:100]}" for c in all_errors]
        failures.append(
            f"tool errors {len(all_errors)} > {checks['max_errors']} ({'; '.join(err_msgs)})"
        )
    if "max_tool_calls" in checks and len(tool_calls) > checks["max_tool_calls"]:
        failures.append(f"tool calls {len(tool_calls)} > {checks['max_tool_calls']}")

    for tc in checks.get("turn_checks", []):
        t = int(tc["turn"])
        t_calls = [c for c in tool_calls if c.turn == t]
        t_names = [c.tool for c in t_calls]
        t_errors = [c for c in t_calls if c.is_error]
        for tool in tc.get("required_tools", []):
            if tool not in t_names:
                failures.append(f"turn {t}: missing required tool {tool}")
        for tool in tc.get("forbidden_tools", []):
            if tool in t_names:
                failures.append(f"turn {t}: called forbidden tool {tool}")
        if "max_errors" in tc and len(t_errors) > tc["max_errors"]:
            failures.append(f"turn {t}: errors {len(t_errors)} > {tc['max_errors']}")

    for assertion in checks.get("tool_arg_assertions", []):
        target_tool = assertion["tool"]
        expected = assertion["args_subset"]
        matching = [c for c in tool_calls if c.tool == target_tool]
        if not matching:
            failures.append(f"arg check failed: {target_tool} never called")
            continue
        ok = any(
            isinstance(c.arguments, dict) and all(c.arguments.get(k) == v for k, v in expected.items())
            for c in matching
        )
        if not ok:
            actuals = [c.arguments for c in matching]
            failures.append(
                f"arg check failed for {target_tool}: expected subset {expected}, got {actuals}"
            )

    if checks.get("submit_uses_previous_preview_id"):
        previews = [
            c.structured_content.get("preview_id")
            for c in tool_calls
            if c.tool == "preview_leave_request"
            and not c.is_error
            and isinstance(c.structured_content, dict)
        ]
        submits = [
            c.arguments.get("preview_id")
            for c in tool_calls
            if c.tool == "submit_leave_request" and isinstance(c.arguments, dict)
        ]
        if not previews or not submits or submits[0] != previews[0]:
            failures.append(
                f"submit_leave_request did not reuse exact preview_id (previews={previews}, submits={submits})"
            )

    if "approved_tags_exact" in checks:
        expected_ids = {setup_tags[tag] for tag in checks["approved_tags_exact"]}
        actual_ids = {
            str(c.arguments.get("request_id", ""))
            for c in tool_calls
            if c.tool == "approve_leave_request" and isinstance(c.arguments, dict)
        }
        if actual_ids != expected_ids:
            failures.append(
                f"approve_leave_request IDs {sorted(actual_ids)} != expected {sorted(expected_ids)}"
            )

    for pattern in checks.get("final_reply_regex_all", []):
        if not re.search(pattern, final_reply, flags=re.IGNORECASE):
            failures.append(f"final reply missing required pattern: {pattern}")

    any_patterns = checks.get("final_reply_regex_any", [])
    if any_patterns and not any(
        re.search(p, final_reply, flags=re.IGNORECASE) for p in any_patterns
    ):
        failures.append(f"final reply matched none of required patterns: {any_patterns}")

    for pattern in checks.get("final_reply_forbidden_regex", []):
        if re.search(pattern, final_reply):
            failures.append(f"final reply matched forbidden pattern: {pattern}")

    return failures


def resolve_binary(explicit: str | None) -> Path:
    if explicit:
        path = Path(explicit).resolve()
        if not path.is_file():
            raise FileNotFoundError(f"Binary not found: {path}")
        return path
    candidate = REPO_ROOT / "rust/app/target/debug/teamstead"
    if candidate.is_file():
        return candidate
    raise FileNotFoundError(
        "Rust debug binary not found. Build it first: "
        "cargo build --locked --manifest-path rust/app/Cargo.toml"
    )


class ManagedLocalStack:
    """Starts an isolated disposable Postgres container + local teamstead server."""

    def __init__(self, binary: Path) -> None:
        check_pg_environment()
        self.binary = binary
        self.pg_port = free_port()
        self.app_port = free_port()
        self.project = f"hr-leave-mcp-eval-{secrets.token_hex(4)}"
        self.pg_admin_pw = secrets.token_hex(16)
        self.pg_app_pw = secrets.token_hex(16)
        self.token_secret = f"eval-secret-{secrets.token_hex(24)}"
        self.issuer = f"http://127.0.0.1:{self.app_port}"
        self.audience = f"{self.issuer}/mcp/employee"
        self.admin_dsn = (
            f"postgresql://hr_admin:{self.pg_admin_pw}@127.0.0.1:{self.pg_port}/hr_leave"
        )
        self.app_dsn = (
            f"postgresql://hr_app:{self.pg_app_pw}@127.0.0.1:{self.pg_port}/hr_leave"
        )
        self.tmpdir = Path(tempfile.mkdtemp(prefix="teamstead-eval-stack-"))
        self._compose_env = os.environ | {
            "POSTGRES_PORT": str(self.pg_port),
            "POSTGRES_DB": "hr_leave",
            "POSTGRES_USER": "hr_admin",
            "POSTGRES_PASSWORD": self.pg_admin_pw,
            "HR_APP_USER": "hr_app",
            "HR_APP_PASSWORD": self.pg_app_pw,
            "COMPOSE_PROJECT_NAME": self.project,
        }
        # Allowlist only synthetic settings. Even an empty APP_PROFILE selects a profile.
        # Never inherit SMTP, Google credentials or an OAuth client registry.
        self._app_env = {
            "DATABASE_URL": self.app_dsn,
            "ADMIN_DATABASE_URL": self.admin_dsn,
            "HOST": "127.0.0.1",
            "PORT": str(self.app_port),
            "DEV_LOGIN_ENABLED": "true",
            "TOKEN_SECRET": self.token_secret,
            "TOKEN_ISSUER": self.issuer,
            "TOKEN_AUDIENCE": self.audience,
            "APP_BASE_URL": self.issuer,
            "STORAGE_LOCAL_DIR": str(self.tmpdir / "storage"),
        }
        self._server: subprocess.Popen[bytes] | None = None

    def __enter__(self) -> ManagedLocalStack:
        try:
            subprocess.run(
                ["docker", "compose", "-f", "docker-compose.yml", "up", "-d", "--wait", "postgres"],
                cwd=REPO_ROOT,
                env=self._compose_env,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            check_pg_environment()
            last_err: Exception | None = None
            for _ in range(30):
                try:
                    with psycopg.connect(self.admin_dsn, autocommit=True) as conn:
                        # The marker is only as good as this check: a database that already
                        # holds tables is not this run's new one, so never mark it.
                        row = conn.execute(
                            "SELECT count(*) FROM pg_catalog.pg_class c "
                            "JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace "
                            "WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'"
                        ).fetchone()
                        if not row or row[0]:
                            raise RuntimeError(
                                f"Refusing to mark the database on port {self.pg_port}: it is not new"
                            )
                        conn.execute(f"COMMENT ON DATABASE hr_leave IS '{DISPOSABLE_MARKER}'")
                    last_err = None
                    break
                except psycopg.OperationalError as exc:
                    last_err = exc
                    time.sleep(0.25)
            if last_err is not None:
                raise last_err
            subprocess.run(
                [str(self.binary), "migrate"],
                cwd=REPO_ROOT,
                env=self._app_env,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            subprocess.run(
                [str(self.binary), "seed"],
                cwd=REPO_ROOT,
                env=self._app_env,
                check=True,
                stdout=subprocess.DEVNULL,
            )
            self._server = subprocess.Popen(
                [str(self.binary), "serve"],
                cwd=REPO_ROOT,
                env=self._app_env,
                stdout=subprocess.DEVNULL,
            )
            health_url = f"{self.issuer}/health"
            for _ in range(50):
                try:
                    r = httpx.get(health_url, timeout=1.0, trust_env=False)
                    if r.status_code == 200:
                        return self
                except httpx.HTTPError:
                    if self._server.poll() is not None:
                        raise RuntimeError(f"teamstead exited early (exit {self._server.returncode})")
                    time.sleep(0.15)
            raise RuntimeError("Timed out waiting for teamstead /health")
        except BaseException:
            self.__exit__(None, None, None)
            raise

    def __exit__(self, *_: Any) -> None:
        # A repeated signal must not interrupt the teardown it started.
        for sig in (signal.SIGTERM, signal.SIGHUP):
            signal.signal(sig, signal.SIG_IGN)
        try:
            if self._server is not None:
                self._server.terminate()
                try:
                    self._server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self._server.kill()
                    self._server.wait(timeout=5)
        finally:
            try:
                down = subprocess.run(
                    ["docker", "compose", "-f", "docker-compose.yml", "down", "-v"],
                    cwd=REPO_ROOT,
                    env=self._compose_env,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE,
                    text=True,
                )
                if down.returncode:
                    raise RuntimeError(f"Compose teardown failed for {self.project}: {down.stderr}")
            finally:
                shutil.rmtree(self.tmpdir, ignore_errors=True)


def write_blind_packet(
    out_md: Path,
    results_by_variant: dict[str, list[dict[str, Any]]],
    seed: int = 42,
) -> Path:
    """Emit a Harness2-style shuffled anonymous comparison packet (POOL_MIXED_SELECT)."""
    rng = random.Random(seed)
    variant_names = list(results_by_variant.keys())
    scenario_ids = [r["id"] for r in results_by_variant[variant_names[0]]]
    lookup = {v: {r["id"]: r for r in rows} for v, rows in results_by_variant.items()}

    key: dict[str, dict[str, str]] = {}
    lines = [
        "# Blind MCP Micro-Harness Comparison",
        "",
        "Candidates are shuffled independently per scenario. One candidate may be the "
        "unmodified baseline; picking baseline is a valid outcome when changes add complexity "
        "without improving tool accuracy or clarity.",
        "",
    ]
    for sid in scenario_ids:
        shuffled = list(variant_names)
        rng.shuffle(shuffled)
        labels = [chr(ord("A") + i) for i in range(len(shuffled))]
        key[sid] = dict(zip(labels, shuffled))
        sample = lookup[shuffled[0]][sid]
        lines.append(f"## {sid} — {sample['category']}")
        lines.append("")
        for i, turn in enumerate(sample["turns"], start=1):
            lines.append(f"- **User turn {i} ({sample['persona']}):** {turn}")
        lines.append("")
        for label, vname in zip(labels, shuffled):
            rec = lookup[vname][sid]
            lines.append(f"### Candidate {label}")
            lines.append(
                f"- Tool calls: `{len(rec['tool_calls'])}` | Tool errors: `{rec['error_count']}`"
            )
            for tc in rec["tool_calls"]:
                err_tag = " [ERROR]" if tc["is_error"] else ""
                lines.append(
                    f"  - T{tc['turn']} `{tc['tool']}({json.dumps(tc['arguments'])})`{err_tag}"
                )
            for i, reply in enumerate(rec["replies"], start=1):
                lines.append(f"- **Reply T{i}:**")
                lines.append("")
                for rline in reply.splitlines() or [""]:
                    lines.append(f"  > {rline}")
                lines.append("")

    out_md.parent.mkdir(parents=True, exist_ok=True)
    out_md.write_text("\n".join(lines), encoding="utf-8")
    key_path = out_md.with_suffix(".key.json")
    key_path.write_text(json.dumps(key, indent=2) + "\n", encoding="utf-8")
    return key_path


def load_variant(spec: str) -> tuple[str, dict[str, Any]]:
    path = Path(spec)
    if not path.is_file():
        path = VARIANTS_DIR / f"{spec}.json"
    if not path.is_file():
        raise FileNotFoundError(f"Variant not found: {spec}")
    data = json.loads(path.read_text(encoding="utf-8"))
    return str(data.get("name") or path.stem), data


def main() -> int:
    # Closing the terminal or a plain kill must still tear the stack down.
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda signum, _frame: sys.exit(128 + signum))
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--variants",
        nargs="+",
        default=["pre-adr147", "baseline"],
        help="Variant names under evals/mcp/variants/ or JSON file paths.",
    )
    parser.add_argument(
        "--scenarios",
        nargs="*",
        help="Optional subset of scenario IDs to run.",
    )
    parser.add_argument(
        "--check-only",
        action="store_true",
        help="Validate overlays, proxy passthrough, and scenario setups without calling Claude.",
    )
    parser.add_argument(
        "--model",
        default="haiku",
        help="Claude CLI model alias/ID for live probes (default: haiku).",
    )
    parser.add_argument(
        "--binary",
        help="Path to teamstead debug binary (defaults to rust/app/target/debug/teamstead).",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        help="Optional directory to write results.json and blind-review.md.",
    )
    parser.add_argument("--seed", type=int, default=42, help="Shuffle seed for blind packet.")
    parser.add_argument("--no-fail", action="store_true", help="Report live scenario failures without exiting 1.")
    parser.add_argument("--allow-identical", action="store_true", help="Allow duplicate MCP contracts.")
    args = parser.parse_args()

    all_scenarios = json.loads(SCENARIOS_PATH.read_text(encoding="utf-8"))["scenarios"]
    if args.scenarios:
        wanted = set(args.scenarios)
        scenarios = [s for s in all_scenarios if s["id"] in wanted]
        missing = wanted - {s["id"] for s in scenarios}
        if missing:
            raise SystemExit(f"Unknown scenario IDs: {sorted(missing)}")
    else:
        scenarios = all_scenarios

    variants = []
    names: set[str] = set()
    for spec in args.variants:
        name, data = load_variant(spec)
        label = name
        index = 1
        while label in names:
            index += 1
            label = f"{name}-{index}"
        names.add(label)
        variants.append((label, data))
    binary = resolve_binary(args.binary)

    with ManagedLocalStack(binary) as stack:
        alice_tok = mint_token(
            "emp-alice",
            issuer=stack.issuer,
            audience=stack.audience,
            secret=stack.token_secret,
        )
        base_init = direct_mcp_rpc(
            stack.audience,
            alice_tok,
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "teamstead-eval", "version": "0.1"},
            },
        )
        base_tools = direct_mcp_rpc(stack.audience, alice_tok, "tools/list", {})

        print("== Variant Contract & Character-Budget Checks ==")
        variant_stats: dict[str, dict[str, Any]] = {}
        contracts: dict[str, str] = {}
        for vname, vdata in variants:
            stats = validate_overlay(base_init, base_tools, vdata)
            contract = json.dumps(
                [apply_overlay_to_initialize(base_init, vdata), apply_overlay_to_tools(base_tools, vdata)],
                sort_keys=True,
            )
            if contract in contracts and not args.allow_identical:
                raise SystemExit(
                    f"Variants {contracts[contract]} and {vname} have identical MCP contracts. "
                    "Pass --allow-identical to run anyway."
                )
            contracts[contract] = vname
            variant_stats[vname] = stats
            print(
                f"  {vname:12s} OK | instructions={stats['instructions_chars']} chars "
                f"({stats['instructions_delta']:+d}) | tools/list={stats['tools_chars']} chars "
                f"({stats['tools_delta']:+d})"
            )

        if args.check_only:
            print("\n== Proxy & Scenario Setup Smoke Checks ==")
            for vname, vdata in variants:
                with MCPOverlayProxy(stack.audience, alice_tok, vdata) as proxy:
                    got_init = direct_mcp_rpc(
                        proxy.url,
                        "unused",
                        "initialize",
                        {
                            "protocolVersion": "2025-11-25",
                            "capabilities": {},
                            "clientInfo": {"name": "check", "version": "0.1"},
                        },
                    )
                    got_tools = direct_mcp_rpc(proxy.url, "unused", "tools/list", {})
                    expected_init = apply_overlay_to_initialize(base_init, vdata)
                    expected_tools = apply_overlay_to_tools(base_tools, vdata)
                    if got_init != expected_init:
                        raise RuntimeError(f"{vname}: initialize overlay mismatch")
                    if got_tools != expected_tools:
                        raise RuntimeError(f"{vname}: tools/list overlay mismatch")
            for sc in scenarios:
                reset_disposable_db(stack.admin_dsn)
                tags = run_setup_actions(
                    stack.audience,
                    sc.get("setup", []),
                    issuer=stack.issuer,
                    audience=stack.audience,
                    secret=stack.token_secret,
                )
                disc = check_balance_invariants(stack.admin_dsn)
                if disc:
                    raise RuntimeError(f"{sc['id']}: setup left {disc} balance discrepancies")
                print(f"  {sc['id']:38s} setup OK (tags={list(tags.keys())})")
            print("\nAll offline contract, proxy, and setup checks passed.")
            return 0

        any_failed = False
        results_by_variant: dict[str, list[dict[str, Any]]] = {}
        for vname, vdata in variants:
            print(f"\n== Running Variant: {vname} (model={args.model}) ==")
            rows: list[dict[str, Any]] = []
            for sc in scenarios:
                reset_disposable_db(stack.admin_dsn)
                tags = run_setup_actions(
                    stack.audience,
                    sc.get("setup", []),
                    issuer=stack.issuer,
                    audience=stack.audience,
                    secret=stack.token_secret,
                )
                persona_tok = mint_token(
                    sc["persona"],
                    issuer=stack.issuer,
                    audience=stack.audience,
                    secret=stack.token_secret,
                )
                with MCPOverlayProxy(stack.audience, persona_tok, vdata) as proxy:
                    run = run_claude_conversation(proxy, sc["turns"], model=args.model)
                    calls = list(proxy.state.tool_calls)

                disc = check_balance_invariants(stack.admin_dsn)
                failures = evaluate_scenario(sc, calls, run["replies"], tags, disc)
                passed = not failures
                any_failed |= not passed
                err_count = sum(1 for c in calls if c.is_error)
                status_icon = "PASS" if passed else "FAIL"
                print(
                    f"  [{status_icon}] {sc['id']:38s} calls={len(calls)} errs={err_count} "
                    f"${run['cost_usd']:.4f} {run['duration_ms']}ms"
                )
                for f in failures:
                    print(f"         - {f}")

                rows.append(
                    {
                        "id": sc["id"],
                        "category": sc["category"],
                        "persona": sc["persona"],
                        "turns": sc["turns"],
                        "passed": passed,
                        "failures": failures,
                        "error_count": err_count,
                        "cost_usd": run["cost_usd"],
                        "duration_ms": run["duration_ms"],
                        "replies": run["replies"],
                        "tool_calls": [
                            {
                                "turn": c.turn,
                                "tool": c.tool,
                                "arguments": c.arguments,
                                "is_error": c.is_error,
                                "http_status": c.http_status,
                                "latency_ms": c.latency_ms,
                                "text": c.text[:400],
                            }
                            for c in calls
                        ],
                    }
                )
            results_by_variant[vname] = rows

    print("\n== Summary ==")
    for vname, rows in results_by_variant.items():
        passed = sum(1 for r in rows if r["passed"])
        errs = sum(r["error_count"] for r in rows)
        cost = sum(r["cost_usd"] for r in rows)
        st = variant_stats[vname]
        print(
            f"  {vname:12s}: {passed}/{len(rows)} passed | tool_errors={errs} | "
            f"cost=${cost:.4f} | instructions={st['instructions_chars']}c | "
            f"tools={st['tools_chars']}c"
        )

    if args.out_dir:
        args.out_dir.mkdir(parents=True, exist_ok=True)
        (args.out_dir / "results.json").write_text(
            json.dumps(
                {
                    "model": args.model,
                    "variant_stats": variant_stats,
                    "results": results_by_variant,
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        if len(results_by_variant) >= 2:
            key_path = write_blind_packet(
                args.out_dir / "blind-review.md", results_by_variant, seed=args.seed
            )
            print(f"\nSaved results to {args.out_dir / 'results.json'}")
            print(f"Saved blind A/B packet to {args.out_dir / 'blind-review.md'} (key: {key_path})")

    return int(any_failed and not args.no_fail)


if __name__ == "__main__":
    raise SystemExit(main())
