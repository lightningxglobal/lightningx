-- The low 41 bits preserve the owner. Each of 19 slots has 100 choices for shard alignment.
ALTER TABLE users ALTER COLUMN email DROP NOT NULL,
    ADD COLUMN owner_id bigint REFERENCES users(id),
    ADD COLUMN trading_label text NOT NULL DEFAULT '',
    ADD COLUMN trading_slot smallint,
    ADD CONSTRAINT trading_directory CHECK (
        (owner_id IS NULL AND trading_slot IS NULL AND email IS NOT NULL AND id < 2199023255552)
        OR (owner_id IS NOT NULL AND owner_id BETWEEN 1 AND 2199023255551
            AND trading_slot IS NOT NULL AND trading_slot BETWEEN 1 AND 19
            AND char_length(trading_label)<=32 AND email IS NULL AND login_name IS NULL
            AND phone IS NULL AND google_sub IS NULL AND password_hash='!'
            AND id BETWEEN 4503599627370496 AND 9007199254740991
            AND id % 2199023255552 = owner_id
            AND id / 2199023255552 BETWEEN 2048+100*(trading_slot-1) AND 2147+100*(trading_slot-1))),
    ADD CONSTRAINT unique_trading_slot UNIQUE(owner_id,trading_slot);
ALTER TABLE account_public_keys ADD COLUMN trading_id bigint REFERENCES users(id);
UPDATE account_public_keys SET trading_id=user_id;
ALTER TABLE account_public_keys ALTER COLUMN trading_id SET NOT NULL;
ALTER TABLE accounts ADD CONSTRAINT wallet_main_only CHECK (user_id NOT BETWEEN 4503599627370496 AND 9007199254740991);
