"""A path ending in a newline is an unknown route."""

from __future__ import annotations

from typing import Any

import httpx
import pytest

TOOLS_LIST = {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}
MCP_ACCEPT = {"accept": "application/json, text/event-stream"}


@pytest.mark.asyncio
async def test_a_path_ending_in_a_newline_is_an_unknown_route(mcp_app: Any) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            unknown = await client.get("/no-such-route")
            assert (unknown.status_code, unknown.text) == (404, "Not Found")

            # Python's $ also matches just before a trailing newline, so Starlette
            # took /health\n for /health, and /mcp/employee\n got past the auth gate.
            answers = [
                await client.get("/health%0A"),
                await client.get("/health%0A/"),  # not redirected to /health%0A first
                await client.get("/admin%0A"),
                await client.get("/payslips/2026-01%0A"),
                await client.post("/mcp/employee%0A", json=TOOLS_LIST, headers=MCP_ACCEPT),
            ]
            for answer in answers:
                assert (answer.status_code, answer.text) == (404, "Not Found")
                assert answer.headers == unknown.headers
