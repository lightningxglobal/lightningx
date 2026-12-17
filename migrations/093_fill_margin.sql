-- Each side carries its original mode. Historical rows remain unknown.
ALTER TABLE fills_recent ADD COLUMN IF NOT EXISTS margin_mode smallint CHECK (margin_mode IN (1,2));
ALTER TABLE fills_archive ADD COLUMN IF NOT EXISTS margin_mode smallint CHECK (margin_mode IN (1,2));

CREATE OR REPLACE VIEW fills AS
    SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side, price_atoms,
           quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id, margin_mode FROM fills_recent
    UNION ALL
    SELECT trade_id, liquidity, order_id, user_id, trading_account_no, side, price_atoms,
           quantity_atoms, fee_atoms, realized_pnl_atoms, created_at, instrument_id, margin_mode FROM fills_archive;

CREATE OR REPLACE VIEW fills_readable AS
SELECT s.symbol, f.trade_id, f.liquidity, f.order_id, f.user_id, f.trading_account_no, f.side,
       f.price_atoms, f.quantity_atoms, f.fee_atoms, f.realized_pnl_atoms, f.created_at,
       CASE f.side WHEN 1 THEN 'buy'::text WHEN 2 THEN 'sell'::text ELSE NULL::text END AS side_name,
       CASE f.liquidity WHEN 1 THEN 'maker'::text WHEN 2 THEN 'taker'::text ELSE NULL::text END AS liquidity_name,
       f.instrument_id, f.margin_mode
  FROM fills f JOIN symbols s ON s.instrument_id = f.instrument_id;

CREATE OR REPLACE FUNCTION fills_view_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO fills_recent VALUES (NEW.trade_id, NEW.liquidity, NEW.order_id, NEW.user_id,
      NEW.trading_account_no, NEW.side, NEW.price_atoms, NEW.quantity_atoms, NEW.fee_atoms,
      NEW.realized_pnl_atoms, NEW.created_at, NEW.instrument_id, NEW.margin_mode);
  RETURN NEW;
END $$;
