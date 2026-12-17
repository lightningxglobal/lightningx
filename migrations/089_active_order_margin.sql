-- Apply at the same drained cutover as 088. Do not infer historical order modes.
UPDATE orders_active o SET flags = flags | CASE WHEN EXISTS (
    SELECT 1 FROM isolated_margin_markets m
    WHERE m.user_id = o.user_id AND m.instrument_id = o.instrument_id
) THEN 4 ELSE 2 END
WHERE (flags & 6) = 0;
