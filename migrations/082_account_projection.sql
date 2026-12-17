-- Sequence reservation alone cannot identify committed changes. Serialize only
-- authorization mutations, never last_seen, signatures or order admission.
CREATE TABLE account_auth_head(singleton boolean PRIMARY KEY CHECK(singleton), revision bigint NOT NULL);
INSERT INTO account_auth_head VALUES(true,0);
CREATE TABLE account_auth_outbox(
 revision bigint PRIMARY KEY, change jsonb NOT NULL, created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 published_at timestamptz
);
CREATE INDEX account_auth_pending ON account_auth_outbox(revision) WHERE published_at IS NULL;

CREATE FUNCTION auth_user_row(u users) RETURNS jsonb LANGUAGE SQL STABLE AS $$
 SELECT jsonb_build_object('kind','user','id',u.id::text,'owner',u.owner_id,
 'managed',u.security_version>0,'security_version',u.security_version,
 'verified',not u.verification_required OR u.email_verified_at IS NOT NULL,
 'frozen',u.self_frozen OR u.admin_frozen)
$$;
CREATE FUNCTION auth_key_row(k account_public_keys) RETURNS jsonb LANGUAGE SQL STABLE AS $$
 SELECT jsonb_build_object('kind','key','id',encode(sha256(convert_to(k.key_id,'UTF8')),'hex'),'owner',k.user_id,'uid',k.trading_id,
 'scope',k.scope,'ips',k.ip_allowlist,
 'expires',floor(extract(epoch FROM k.expires_at))::bigint,'removed',k.revoked_at IS NOT NULL)
$$;
CREATE VIEW account_auth_snapshot AS
 SELECT auth_user_row(u) AS change FROM users u
 UNION ALL SELECT auth_key_row(k) FROM account_public_keys k WHERE revoked_at IS NULL AND expires_at>now()
 UNION ALL SELECT jsonb_build_object('kind','session','id',sid) FROM account_sessions WHERE revoked_at IS NOT NULL AND expires_at>now()
 UNION ALL SELECT jsonb_build_object('kind','revoked','id',fingerprint) FROM account_revoked_keys;

CREATE FUNCTION emit_account_auth() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE payload jsonb; n bigint;
BEGIN
 CASE TG_TABLE_NAME
 WHEN 'users' THEN
   IF TG_OP='DELETE' THEN payload=jsonb_build_object('kind','user','id',OLD.id::text,'removed',true);
   ELSE
     payload=auth_user_row(NEW);
     IF TG_OP='UPDATE' AND auth_user_row(OLD)=payload THEN RETURN NULL; END IF;
   END IF;
 WHEN 'account_sessions' THEN
   IF TG_OP='DELETE' THEN
     IF OLD.revoked_at IS NULL OR OLD.expires_at>now() THEN RETURN NULL; END IF;
     payload=jsonb_build_object('kind','session','id',OLD.sid,'removed',true);
   ELSE
     IF NEW.revoked_at IS NULL THEN RETURN NULL; END IF;
     payload=jsonb_build_object('kind','session','id',NEW.sid);
   END IF;
 WHEN 'account_public_keys' THEN
   IF TG_OP='DELETE' THEN payload=jsonb_build_object('kind','key','id',encode(sha256(convert_to(OLD.key_id,'UTF8')),'hex'),'removed',true);
   ELSE payload=auth_key_row(NEW); END IF;
 WHEN 'account_revoked_keys' THEN payload=jsonb_build_object('kind','revoked','id',NEW.fingerprint);
 END CASE;
 UPDATE account_auth_head SET revision=revision+1 RETURNING revision INTO n;
 INSERT INTO account_auth_outbox(revision,change) VALUES(n,payload);
 RETURN NULL;
END $$;
CREATE TRIGGER account_auth_user AFTER INSERT OR DELETE OR UPDATE OF security_version,owner_id,self_frozen,admin_frozen,verification_required,email_verified_at ON users FOR EACH ROW EXECUTE FUNCTION emit_account_auth();
CREATE TRIGGER account_auth_session AFTER INSERT OR DELETE OR UPDATE OF revoked_at ON account_sessions FOR EACH ROW EXECUTE FUNCTION emit_account_auth();
CREATE TRIGGER account_auth_key AFTER INSERT OR DELETE OR UPDATE ON account_public_keys FOR EACH ROW EXECUTE FUNCTION emit_account_auth();
CREATE TRIGGER account_auth_revoked AFTER INSERT ON account_revoked_keys FOR EACH ROW EXECUTE FUNCTION emit_account_auth();
