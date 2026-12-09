ALTER TABLE adl_cases ADD COLUMN settlement_plan JSONB
    CHECK (settlement_plan IS NULL OR (
        settlement_price_ticks IS NOT NULL
        AND jsonb_typeof(settlement_plan) = 'object'
        AND settlement_plan ?& ARRAY['price_ticks', 'bankrupt', 'counterparty']
        AND settlement_plan->'price_ticks' = to_jsonb(settlement_price_ticks)
        AND jsonb_typeof(settlement_plan->'bankrupt') = 'object'
        AND jsonb_typeof(settlement_plan->'counterparty') = 'object'
    ));
