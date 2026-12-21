-- Test DDL must check the connected database without trusting its search_path.
DO $guard$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_catalog.pg_database
        WHERE datname OPERATOR(pg_catalog.=) pg_catalog.current_database()
          AND pg_catalog.shobj_description(oid, 'pg_database')
              OPERATOR(pg_catalog.=) 'hr-leave-disposable-test'
    ) THEN
        RAISE EXCEPTION 'Refusing to migrate or truncate an unmarked database';
    END IF;
END
$guard$;
