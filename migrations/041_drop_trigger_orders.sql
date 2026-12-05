-- 041: trigger orders live in `orders` as status untriggered (7); the
-- separate trigger_orders table (026) goes (design D8).
--
-- Deployment wipes the database first (design D9). On a database that
-- still has trigger_orders rows this file refuses to run and changes
-- nothing: the whole file is one transaction.
SET lock_timeout = '5s';

DO $$
BEGIN
    -- Nested: the inner query is only planned once the table is known to exist.
    IF to_regclass('trigger_orders') IS NOT NULL THEN
        IF EXISTS (SELECT 1 FROM trigger_orders) THEN
            RAISE EXCEPTION 'trigger_orders is not empty: wipe the database before 041 (design D9)';
        END IF;
    END IF;
END $$;

DROP TABLE IF EXISTS trigger_orders;

RESET lock_timeout;
