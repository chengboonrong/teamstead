"""CLI runner for the hourly Google Workspace Directory reconcile job.

Usage:
  uv run python -m hr_leave_mcp.reconcile_job --once
  uv run python -m hr_leave_mcp.reconcile_job --interval-seconds 3600
"""
from __future__ import annotations

import argparse
import logging
import time

from hr_leave_mcp.config import get_settings
from hr_leave_mcp.db import Database
from hr_leave_mcp.directory_reconcile import (
    DirectoryReconcileService,
    build_directory_client_from_settings,
)
from hr_leave_mcp.domain import LeaveDomainService

logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
logger = logging.getLogger(__name__)


def main(argv: list[str] | None = None) -> int:
    settings = get_settings()
    parser = argparse.ArgumentParser(
        description="Reconcile ACTIVE employees against Google Workspace Directory."
    )
    parser.add_argument(
        "--once",
        action="store_true",
        help="Run a single reconcile cycle and exit (for cron/scheduled tasks).",
    )
    parser.add_argument(
        "--interval-seconds",
        type=int,
        default=settings.directory_reconcile_interval_seconds,
        help="Sleep interval between cycles when not using --once (default: 3600).",
    )
    args = parser.parse_args(argv)

    db = Database(settings.database_url, min_size=1, max_size=2)
    try:
        domain = LeaveDomainService(db)
        directory_client = build_directory_client_from_settings(settings)
        reconciler = DirectoryReconcileService(db, domain, directory_client)

        if args.once:
            res = reconciler.run_once()
            logger.info(
                "Reconcile finished: checked=%d suspended=%s",
                res.checked_active_count,
                res.suspended_employee_ids,
            )
            return 0

        while True:
            try:
                reconciler.run_once()
            except Exception:
                logger.exception("Google Directory reconcile cycle failed")
            time.sleep(max(60, args.interval_seconds))
    finally:
        db.close()


if __name__ == "__main__":
    raise SystemExit(main())
