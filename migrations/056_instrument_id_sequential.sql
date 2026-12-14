-- A symbol gets its instrument ID when it is created: the next one after the
-- largest allocated. An explicit ID is kept. IDs of existing symbols that have
-- none are allocated now, in creation order. Allocation takes a lock so two
-- creations cannot get the same ID.
CREATE FUNCTION allocate_instrument_id() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.instrument_id IS NULL THEN
        PERFORM pg_advisory_xact_lock(hashtextextended('lightning:instrument-id', 0));
        SELECT COALESCE(MAX(instrument_id), 0) + 1 INTO NEW.instrument_id FROM symbols;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER allocate_instrument_id
    BEFORE INSERT ON symbols
    FOR EACH ROW EXECUTE FUNCTION allocate_instrument_id();

DO $$
DECLARE
    pending RECORD;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('lightning:instrument-id', 0));
    FOR pending IN SELECT symbol FROM symbols WHERE instrument_id IS NULL ORDER BY created_at, symbol LOOP
        UPDATE symbols
           SET instrument_id = (SELECT COALESCE(MAX(instrument_id), 0) + 1 FROM symbols)
         WHERE symbol = pending.symbol;
    END LOOP;
END;
$$;
