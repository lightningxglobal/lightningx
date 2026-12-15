-- P-026 cutover: existing rows move into the tiers, the old tables are kept as
-- *_old, and the old names become UNION ALL views over the tiers. INSTEAD OF
-- triggers keep plain INSERT / UPDATE / DELETE by the old names working
-- (tests, scripts, the OMS trigger SQL); the pg-writer writes the tiers directly.
-- Terminal order statuses are 4 filled, 5 canceled, 6 rejected.

-- 1. Month partitions for every month an archived row falls in.
DO $$
DECLARE m DATE;
BEGIN
  FOR m IN SELECT DISTINCT date_trunc('month', updated_at)::date FROM orders
            WHERE status IN (4, 5, 6) AND updated_at < now() - interval '7 days' LOOP
    PERFORM p026_ensure_month('orders_archive', m);
  END LOOP;
  FOR m IN SELECT DISTINCT date_trunc('month', created_at)::date FROM trades
            WHERE created_at < now() - interval '7 days' LOOP
    PERFORM p026_ensure_month('trades_archive', m);
  END LOOP;
  FOR m IN SELECT DISTINCT date_trunc('month', created_at)::date FROM fills
            WHERE created_at < now() - interval '7 days' LOOP
    PERFORM p026_ensure_month('fills_archive', m);
  END LOOP;
  FOR m IN SELECT DISTINCT date_trunc('month', created_at)::date FROM matching_events
            WHERE created_at < now() - interval '7 days' LOOP
    PERFORM p026_ensure_month('matching_events_archive', m);
  END LOOP;
END $$;

-- 2. Move the rows.
INSERT INTO orders_active
SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
       price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
       parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id
  FROM orders WHERE status NOT IN (4, 5, 6);
INSERT INTO orders_recent
SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
       price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
       parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id,
       updated_at
  FROM orders WHERE status IN (4, 5, 6) AND updated_at >= now() - interval '7 days';
INSERT INTO orders_archive
SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
       price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
       parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id,
       updated_at
  FROM orders WHERE status IN (4, 5, 6) AND updated_at < now() - interval '7 days';

INSERT INTO trades_recent (trade_id, buy_order_id, sell_order_id, taker_side, price_atoms,
                           quantity_atoms, created_at, instrument_id)
SELECT trade_id, buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms,
       created_at, instrument_id FROM trades WHERE created_at >= now() - interval '7 days';
INSERT INTO trades_archive (trade_id, buy_order_id, sell_order_id, taker_side, price_atoms,
                            quantity_atoms, created_at, instrument_id)
SELECT trade_id, buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms,
       created_at, instrument_id FROM trades WHERE created_at < now() - interval '7 days';

INSERT INTO fills_recent SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side,
       price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id
  FROM fills WHERE created_at >= now() - interval '7 days';
INSERT INTO fills_archive SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side,
       price_atoms, quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id
  FROM fills WHERE created_at < now() - interval '7 days';

INSERT INTO matching_events_recent SELECT sequence, response_stream_id, event_kind, order_id,
       client_order_id, participant_id, counterparty_order_id, price_ticks, quantity_lots,
       remaining_lots, ts_ns, payload_version, created_at, instrument_id
  FROM matching_events WHERE created_at >= now() - interval '7 days';
INSERT INTO matching_events_archive SELECT sequence, response_stream_id, event_kind, order_id,
       client_order_id, participant_id, counterparty_order_id, price_ticks, quantity_lots,
       remaining_lots, ts_ns, payload_version, created_at, instrument_id
  FROM matching_events WHERE created_at < now() - interval '7 days';

-- 3. Swap names. The *_readable views follow renamed tables, so recreate them
-- from their own definitions on top of the new views.
DO $$
DECLARE v TEXT; def TEXT; defs TEXT[] := '{}'; names TEXT[] := ARRAY['orders_readable',
  'trades_readable', 'fills_readable', 'matching_events_readable'];
BEGIN
  FOREACH v IN ARRAY names LOOP
    defs := defs || pg_get_viewdef(v::regclass, true);
    EXECUTE format('DROP VIEW %I', v);
  END LOOP;
  ALTER TABLE orders RENAME TO orders_old;
  ALTER TABLE trades RENAME TO trades_old;
  ALTER TABLE fills RENAME TO fills_old;
  ALTER TABLE matching_events RENAME TO matching_events_old;

  CREATE VIEW orders AS
    SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
           price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
           parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id
      FROM orders_active
    UNION ALL
    SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
           price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
           parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id
      FROM orders_recent
    UNION ALL
    SELECT id, user_id, trading_account_no, side, order_type, time_in_force, flags, source,
           price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms, trigger_direction,
           parent_order_id, status, reason, client_order_id, created_at, updated_at, instrument_id
      FROM orders_archive;
  CREATE VIEW trades AS
    SELECT trade_id, buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms,
           price, quantity, created_at, instrument_id FROM trades_recent
    UNION ALL
    SELECT trade_id, buy_order_id, sell_order_id, taker_side, price_atoms, quantity_atoms,
           price, quantity, created_at, instrument_id FROM trades_archive;
  CREATE VIEW fills AS
    SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side, price_atoms,
           quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id FROM fills_recent
    UNION ALL
    SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side, price_atoms,
           quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id FROM fills_archive;
  CREATE VIEW matching_events AS
    SELECT sequence, response_stream_id, event_kind, order_id, client_order_id, participant_id,
           counterparty_order_id, price_ticks, quantity_lots, remaining_lots, ts_ns,
           payload_version, created_at, instrument_id FROM matching_events_recent
    UNION ALL
    SELECT sequence, response_stream_id, event_kind, order_id, client_order_id, participant_id,
           counterparty_order_id, price_ticks, quantity_lots, remaining_lots, ts_ns,
           payload_version, created_at, instrument_id FROM matching_events_archive;

  FOR i IN 1..array_length(names, 1) LOOP
    EXECUTE format('CREATE VIEW %I AS %s', names[i], defs[i]);
  END LOOP;
  -- Readers that want live orders only read the active tier.
  EXECUTE format('CREATE VIEW orders_active_readable AS %s',
                 replace(defs[1], 'FROM orders o', 'FROM orders_active o'));
END $$;

-- 4. Writes by the old names. Orders land in the tier their status says and
-- move to `orders_recent` when an update makes them terminal.
CREATE FUNCTION orders_view_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.status IN (4, 5, 6) THEN
    INSERT INTO orders_recent (id, user_id, trading_account_no, side, order_type, time_in_force,
        flags, source, price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms,
        trigger_direction, parent_order_id, status, reason, client_order_id, created_at,
        updated_at, instrument_id, closed_at)
    VALUES (NEW.id, NEW.user_id, NEW.trading_account_no, NEW.side, NEW.order_type,
        NEW.time_in_force, NEW.flags, NEW.source, NEW.price_atoms, NEW.quantity_atoms,
        NEW.filled_atoms, NEW.trigger_price_atoms, NEW.trigger_direction, NEW.parent_order_id,
        NEW.status, NEW.reason, NEW.client_order_id, NEW.created_at, NEW.updated_at,
        NEW.instrument_id, NEW.updated_at);
  ELSE
    INSERT INTO orders_active (id, user_id, trading_account_no, side, order_type, time_in_force,
        flags, source, price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms,
        trigger_direction, parent_order_id, status, reason, client_order_id, created_at,
        updated_at, instrument_id)
    VALUES (NEW.id, NEW.user_id, NEW.trading_account_no, NEW.side, NEW.order_type,
        NEW.time_in_force, NEW.flags, NEW.source, NEW.price_atoms, NEW.quantity_atoms,
        NEW.filled_atoms, NEW.trigger_price_atoms, NEW.trigger_direction, NEW.parent_order_id,
        NEW.status, NEW.reason, NEW.client_order_id, NEW.created_at, NEW.updated_at,
        NEW.instrument_id);
  END IF;
  RETURN NEW;
END $$;

CREATE FUNCTION orders_view_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.id <> OLD.id OR NEW.user_id <> OLD.user_id THEN
    RAISE EXCEPTION 'orders: id and user_id cannot change';
  END IF;
  -- An active order that turns terminal moves to the recent tier.
  IF NEW.status IN (4, 5, 6) AND EXISTS
       (SELECT 1 FROM orders_active WHERE user_id = OLD.user_id AND id = OLD.id) THEN
    DELETE FROM orders_active WHERE user_id = OLD.user_id AND id = OLD.id;
    INSERT INTO orders_recent (id, user_id, trading_account_no, side, order_type, time_in_force,
        flags, source, price_atoms, quantity_atoms, filled_atoms, trigger_price_atoms,
        trigger_direction, parent_order_id, status, reason, client_order_id, created_at,
        updated_at, instrument_id, closed_at)
    VALUES (NEW.id, NEW.user_id, NEW.trading_account_no, NEW.side, NEW.order_type,
        NEW.time_in_force, NEW.flags, NEW.source, NEW.price_atoms, NEW.quantity_atoms,
        NEW.filled_atoms, NEW.trigger_price_atoms, NEW.trigger_direction, NEW.parent_order_id,
        NEW.status, NEW.reason, NEW.client_order_id, NEW.created_at, NEW.updated_at,
        NEW.instrument_id, NEW.updated_at);
    RETURN NEW;
  END IF;
  UPDATE orders_active SET trading_account_no = NEW.trading_account_no, side = NEW.side,
      order_type = NEW.order_type, time_in_force = NEW.time_in_force, flags = NEW.flags,
      source = NEW.source, price_atoms = NEW.price_atoms, quantity_atoms = NEW.quantity_atoms,
      filled_atoms = NEW.filled_atoms, trigger_price_atoms = NEW.trigger_price_atoms,
      trigger_direction = NEW.trigger_direction, parent_order_id = NEW.parent_order_id,
      status = NEW.status, reason = NEW.reason, client_order_id = NEW.client_order_id,
      created_at = NEW.created_at, updated_at = NEW.updated_at, instrument_id = NEW.instrument_id
    WHERE user_id = OLD.user_id AND id = OLD.id;
  IF FOUND THEN RETURN NEW; END IF;
  UPDATE orders_recent SET trading_account_no = NEW.trading_account_no, side = NEW.side,
      order_type = NEW.order_type, time_in_force = NEW.time_in_force, flags = NEW.flags,
      source = NEW.source, price_atoms = NEW.price_atoms, quantity_atoms = NEW.quantity_atoms,
      filled_atoms = NEW.filled_atoms, trigger_price_atoms = NEW.trigger_price_atoms,
      trigger_direction = NEW.trigger_direction, parent_order_id = NEW.parent_order_id,
      status = NEW.status, reason = NEW.reason, client_order_id = NEW.client_order_id,
      created_at = NEW.created_at, updated_at = NEW.updated_at, instrument_id = NEW.instrument_id
    WHERE user_id = OLD.user_id AND id = OLD.id;
  IF FOUND THEN RETURN NEW; END IF;
  UPDATE orders_archive SET trading_account_no = NEW.trading_account_no, side = NEW.side,
      order_type = NEW.order_type, time_in_force = NEW.time_in_force, flags = NEW.flags,
      source = NEW.source, price_atoms = NEW.price_atoms, quantity_atoms = NEW.quantity_atoms,
      filled_atoms = NEW.filled_atoms, trigger_price_atoms = NEW.trigger_price_atoms,
      trigger_direction = NEW.trigger_direction, parent_order_id = NEW.parent_order_id,
      status = NEW.status, reason = NEW.reason, client_order_id = NEW.client_order_id,
      created_at = NEW.created_at, updated_at = NEW.updated_at, instrument_id = NEW.instrument_id
    WHERE user_id = OLD.user_id AND id = OLD.id;
  RETURN NEW;
END $$;

CREATE FUNCTION orders_view_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM orders_active WHERE user_id = OLD.user_id AND id = OLD.id;
  DELETE FROM orders_recent WHERE user_id = OLD.user_id AND id = OLD.id;
  DELETE FROM orders_archive WHERE user_id = OLD.user_id AND id = OLD.id;
  RETURN OLD;
END $$;

CREATE TRIGGER orders_ins INSTEAD OF INSERT ON orders FOR EACH ROW EXECUTE FUNCTION orders_view_insert();
CREATE TRIGGER orders_upd INSTEAD OF UPDATE ON orders FOR EACH ROW EXECUTE FUNCTION orders_view_update();
CREATE TRIGGER orders_del INSTEAD OF DELETE ON orders FOR EACH ROW EXECUTE FUNCTION orders_view_delete();

CREATE FUNCTION trades_view_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO trades_recent (trade_id, buy_order_id, sell_order_id, taker_side, price_atoms,
      quantity_atoms, created_at, instrument_id)
  VALUES (NEW.trade_id, NEW.buy_order_id, NEW.sell_order_id, NEW.taker_side, NEW.price_atoms,
      NEW.quantity_atoms, NEW.created_at, NEW.instrument_id);
  RETURN NEW;
END $$;
CREATE FUNCTION trades_view_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM trades_recent WHERE instrument_id = OLD.instrument_id AND trade_id = OLD.trade_id;
  DELETE FROM trades_archive WHERE created_at = OLD.created_at
     AND instrument_id = OLD.instrument_id AND trade_id = OLD.trade_id;
  RETURN OLD;
END $$;
CREATE TRIGGER trades_ins INSTEAD OF INSERT ON trades FOR EACH ROW EXECUTE FUNCTION trades_view_insert();
CREATE TRIGGER trades_del INSTEAD OF DELETE ON trades FOR EACH ROW EXECUTE FUNCTION trades_view_delete();

CREATE FUNCTION fills_view_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO fills_recent VALUES (NEW.trade_id, NEW.liquidity, NEW.order_id, NEW.user_id,
      NEW.trading_account_no, NEW.side, NEW.price_atoms, NEW.quantity_atoms, NEW.fee_atoms,
      NEW.realized_pnl_atoms, NEW.created_at, NEW.instrument_id);
  RETURN NEW;
END $$;
CREATE FUNCTION fills_view_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM fills_recent WHERE user_id = OLD.user_id AND instrument_id = OLD.instrument_id
     AND trade_id = OLD.trade_id AND liquidity = OLD.liquidity;
  DELETE FROM fills_archive WHERE created_at = OLD.created_at AND user_id = OLD.user_id
     AND instrument_id = OLD.instrument_id AND trade_id = OLD.trade_id AND liquidity = OLD.liquidity;
  RETURN OLD;
END $$;
CREATE TRIGGER fills_ins INSTEAD OF INSERT ON fills FOR EACH ROW EXECUTE FUNCTION fills_view_insert();
CREATE TRIGGER fills_del INSTEAD OF DELETE ON fills FOR EACH ROW EXECUTE FUNCTION fills_view_delete();

CREATE FUNCTION matching_events_view_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO matching_events_recent VALUES (NEW.sequence, NEW.response_stream_id, NEW.event_kind,
      NEW.order_id, NEW.client_order_id, NEW.participant_id, NEW.counterparty_order_id,
      NEW.price_ticks, NEW.quantity_lots, NEW.remaining_lots, NEW.ts_ns, NEW.payload_version,
      NEW.created_at, NEW.instrument_id);
  RETURN NEW;
END $$;
CREATE FUNCTION matching_events_view_delete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM matching_events_recent WHERE instrument_id = OLD.instrument_id
     AND response_stream_id = OLD.response_stream_id AND sequence = OLD.sequence;
  DELETE FROM matching_events_archive WHERE created_at = OLD.created_at
     AND instrument_id = OLD.instrument_id AND response_stream_id = OLD.response_stream_id
     AND sequence = OLD.sequence;
  RETURN OLD;
END $$;
CREATE TRIGGER matching_events_ins INSTEAD OF INSERT ON matching_events FOR EACH ROW EXECUTE FUNCTION matching_events_view_insert();
CREATE TRIGGER matching_events_del INSTEAD OF DELETE ON matching_events FOR EACH ROW EXECUTE FUNCTION matching_events_view_delete();

-- Column defaults of the old tables, so inserts by the old names that leave
-- these columns out keep working.
ALTER VIEW orders ALTER COLUMN trading_account_no SET DEFAULT 0;
ALTER VIEW orders ALTER COLUMN flags SET DEFAULT 0;
ALTER VIEW orders ALTER COLUMN filled_atoms SET DEFAULT 0;
ALTER VIEW orders ALTER COLUMN created_at SET DEFAULT now();
ALTER VIEW orders ALTER COLUMN updated_at SET DEFAULT now();
ALTER VIEW trades ALTER COLUMN created_at SET DEFAULT now();
ALTER VIEW fills ALTER COLUMN trading_account_no SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN response_stream_id SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN client_order_id SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN participant_id SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN counterparty_order_id SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN price_ticks SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN quantity_lots SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN remaining_lots SET DEFAULT 0;
ALTER VIEW matching_events ALTER COLUMN payload_version SET DEFAULT 1;
ALTER VIEW matching_events ALTER COLUMN created_at SET DEFAULT now();
