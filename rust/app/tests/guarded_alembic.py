"""Check the reference migration on the actual SQLAlchemy connection, including URL probes."""

import os
from pathlib import Path

from alembic.config import main
from sqlalchemy import event
from sqlalchemy.engine import Engine

if os.environ.get("HR_ALLOW_TEST_TRUNCATE") != "1" or not os.environ.get("ADMIN_DATABASE_URL"):
    raise SystemExit("Test migrations require HR_ALLOW_TEST_TRUNCATE=1 and ADMIN_DATABASE_URL")


@event.listens_for(Engine, "connect")
def check_disposable(connection, _record):
    with connection.cursor() as cursor:
        cursor.execute((Path(__file__).parents[1] / "src/disposable.sql").read_text())
    connection.commit()


main()
