"""Request body caps: 1 MiB by default, the file cap plus 1 MiB on upload routes."""

from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any
from uuid import uuid4

import httpx
import pytest

MIB = 1024 * 1024
FORM = {"content-type": "application/x-www-form-urlencoded"}


async def _chunks(total: int) -> AsyncIterator[bytes]:
    # No Content-Length: httpx sends these as a chunked body.
    for _ in range(total // (64 * 1024)):
        yield b"x" * (64 * 1024)


@pytest.mark.asyncio
async def test_request_bodies_over_the_route_cap_get_413(mcp_app: Any) -> None:
    async with mcp_app.router.lifespan_context(mcp_app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=mcp_app), base_url="http://testserver"
        ) as client:
            declared = await client.post("/token", content=b"x" * (MIB + 1), headers=FORM)
            assert (declared.status_code, declared.text) == (413, "Request body too large")

            streamed = await client.post("/token", content=_chunks(2 * MIB), headers=FORM)
            assert (streamed.status_code, streamed.text) == (413, "Request body too large")

            at_cap = await client.post("/token", content=b"x" * MIB, headers=FORM)
            assert at_cap.status_code != 413

            # Upload routes take their file cap, for POST only; /mcp/employee keeps
            # FastMCP's own.
            document = f"/leave/{uuid4()}/document"
            upload = await client.post(document, content=b"x" * (2 * MIB))
            assert upload.status_code != 413
            download = await client.request("GET", document, content=b"x" * (2 * MIB))
            assert download.status_code == 413
            mcp = await client.post("/mcp/employee", content=b"x" * (2 * MIB))
            assert mcp.status_code == 401
