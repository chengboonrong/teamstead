"""Private object storage abstraction for payslip PDFs and leave documents.

Only the domain module reads or writes object storage. Objects are never
exposed by public URL.
"""
from __future__ import annotations

from pathlib import Path
from typing import Protocol


class ObjectNotFoundError(Exception):
    """Raised when an object key does not exist in private storage."""


class InvalidObjectKeyError(ValueError):
    """Raised when an object key attempts path traversal or is malformed."""


class ObjectStorage(Protocol):
    def put_bytes(self, key: str, data: bytes, *, content_type: str) -> None: ...

    def get_bytes(self, key: str) -> bytes: ...

    def exists(self, key: str) -> bool: ...


class LocalPrivateStorage:
    """Filesystem-backed private object store for local development and single-node runs."""

    def __init__(self, root_dir: str | Path) -> None:
        self._root = Path(root_dir).resolve()
        self._root.mkdir(parents=True, exist_ok=True)

    @property
    def root_dir(self) -> Path:
        return self._root

    def _safe_path(self, key: str) -> Path:
        if not key or "\x00" in key or key.startswith("/") or key.startswith("\\"):
            raise InvalidObjectKeyError("Invalid object storage key.")
        candidate = (self._root / key).resolve()
        if not candidate.is_relative_to(self._root) or candidate == self._root:
            raise InvalidObjectKeyError("Object key escapes private storage root.")
        return candidate

    def put_bytes(self, key: str, data: bytes, *, content_type: str) -> None:
        path = self._safe_path(key)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def get_bytes(self, key: str) -> bytes:
        path = self._safe_path(key)
        if not path.is_file():
            raise ObjectNotFoundError(f"Object not found: {key}")
        return path.read_bytes()

    def exists(self, key: str) -> bool:
        path = self._safe_path(key)
        return path.is_file()


def build_synthetic_pdf(title: str) -> bytes:
    """Create a tiny valid synthetic PDF document (contains zero pay figures)."""
    safe_title = title.replace("(", "[").replace(")", "]").replace("\\", "/")
    stream_body = f"BT /F1 12 Tf 50 720 Td ({safe_title}) Tj ET".encode("latin-1")
    objects = [
        b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n",
        b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n",
        (
            b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            b"/Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n"
        ),
        (
            f"4 0 obj << /Length {len(stream_body)} >> stream\n".encode("latin-1")
            + stream_body
            + b"\nendstream endobj\n"
        ),
        b"5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n",
    ]
    buf = bytearray(b"%PDF-1.4\n")
    offsets: list[int] = []
    for obj in objects:
        offsets.append(len(buf))
        buf.extend(obj)
    xref_pos = len(buf)
    buf.extend(f"xref\n0 {len(objects) + 1}\n".encode("latin-1"))
    buf.extend(b"0000000000 65535 f \n")
    for off in offsets:
        buf.extend(f"{off:010d} 00000 n \n".encode("latin-1"))
    buf.extend(
        (
            f"trailer << /Size {len(objects) + 1} /Root 1 0 R >>\n"
            f"startxref\n{xref_pos}\n%%EOF\n"
        ).encode("latin-1")
    )
    return bytes(buf)
