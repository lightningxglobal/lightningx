ALTER TABLE symbols
    ADD COLUMN instrument_id INTEGER UNIQUE,
    ADD CHECK (instrument_id IS NULL OR (
        instrument_id BETWEEN 1 AND 65535 AND octet_length(symbol) BETWEEN 1 AND 16
    ));

CREATE FUNCTION protect_allocated_instrument_id() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        IF OLD.instrument_id IS NOT NULL THEN
            RAISE EXCEPTION 'cannot delete a symbol with an allocated instrument ID';
        END IF;
        RETURN OLD;
    END IF;
    IF OLD.instrument_id IS NOT NULL
        AND (NEW.instrument_id IS DISTINCT FROM OLD.instrument_id OR NEW.symbol <> OLD.symbol) THEN
        RAISE EXCEPTION 'cannot change an allocated instrument ID or its symbol';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER protect_allocated_instrument_id
    BEFORE UPDATE OF instrument_id, symbol OR DELETE ON symbols
    FOR EACH ROW EXECUTE FUNCTION protect_allocated_instrument_id();
