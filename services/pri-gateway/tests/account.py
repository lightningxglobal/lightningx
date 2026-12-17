"""Run with gateway, account-service, lightning-data, oms, risk-feed,
exchange-engine, pg-writer and aeronmd on PATH. All resources are disposable."""
from contextlib import ExitStack, closing
import json
from pathlib import Path
import secrets
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import Request

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import admin as administration
import email_provider, public_keys, trading_directory
from catalog_fixture import setup, docker, http, wait, stop
from run_gateway_oms_smoke import free_ports
from check_ws_login_after_account_register import Ws, transfer_to_trading


def run(root, env, sql):
    with email_provider.provider(root) as (provider, messages, private):
        exercise(root, env, sql, provider, messages, private)


def exercise(root, env, sql, provider, messages, private):
    admin, management, feed = free_ports(3)
    cfg = root / 'trading.json'
    cfg.write_text(json.dumps(dict(catalog=json.loads(env.config.read_text())['catalog'],
                                   trading_catalog_version=1, catalog_worker_capacity=64)))
    key = secrets.token_hex(32)
    marks = root / 'marks.json'
    marks.write_text(json.dumps([dict(symbol='BTC_USDT', price_atoms=10000000000,
                                     as_of_unix_ms=time.time_ns() // 1000000)]))
    common = dict(DATABASE_URL=env.database, CATALOG_CONFIG=str(cfg), EXCHANGE_JWT_SECRET=key,
                  AERON_DIR=env.ipc, AERON_TRANSPORT='ipc', AERON_DIR_DELETE_ON_START='false',
                  AERON_DIR_DELETE_ON_SHUTDOWN='false', DESK_SPIN='false', ENGINE_IDLE_SPINS='0',
                  PERSIST_QUEUE_CAP='16384', PG_WRITER_QUEUE='65536', PG_RECONCILE_SECS='0',
                  SYMBOLS='BTC_USDT', OMS_SHARD_COUNT='1', ORDER_UPDATE_STREAM_COUNT='1',
                  OMS_MGMT_TOKEN=secrets.token_hex(32), WS_INLINE_ORDER_SUBMITTED='1')
    for binary in ['pg-writer', 'exchange-engine']:
        env.launch(binary, **common)
    env.launch('risk-feed', **common, RISK_FEED_GRPC_ADDR=f'127.0.0.1:{feed}',
               RISK_FEED_TEST_MARKS_FILE=str(marks))
    coins=json.dumps(dict(amount_atoms=10**9,window_seconds=3600,cooldown_seconds=60,max_requests=2))
    oms_config = dict(common, OMS_TEST_COINS=coins, OMS_GATEWAY_IDS='7,8', OMS_SHARD_ID='0', OMS_ADMIN_PORT=str(admin),
               RISK_FEED_GRPC_URL=f'http://127.0.0.1:{feed}', MARK_STALE_MS='3600000',
               MGMT_ADDR=f'127.0.0.1:{management}')
    oms = env.launch('oms', **oms_config)
    probe = Request(f'http://127.0.0.1:{management}/mgmt/v1/mark-prices',
                    headers={'Authorization': 'Bearer ' + common['OMS_MGMT_TOKEN']})
    wait(lambda: any(m['fresh'] for m in json.load(http.open(probe, timeout=1))['marks']))
    control=dict(ACCOUNT_ADMIN_TOKEN=secrets.token_hex(32),ACCOUNT_ADMIN_ACTOR="11")
    rules=json.dumps(dict(asset='USDT',window_days=30,thresholds=[dict(tier=2,min_notional=0,min_assets=1),dict(tier=3,min_notional=25000000000,min_assets=0)]))
    totp_key = secrets.token_hex(32)
    trust = root / 'trust.json'
    trust.write_text(json.dumps({'7':'TEST_GW7','8':'TEST_GW8'}))
    peers = dict(ACCOUNT_GATEWAY_CONFIG=str(trust),TEST_GW7=secrets.token_hex(32),TEST_GW8=secrets.token_hex(32))
    feed_config = root / 'projection.json'
    broker = json.loads(env.config.read_text())['catalog']['redpanda']['brokers'][0]
    docker('exec', env.rp, 'rpk', 'topic', 'create', 'auth.changes', '-p', '1', '-r', '1', '-X', 'brokers='+broker)
    feed_config.write_text(json.dumps(dict(grpc=f'127.0.0.1:{free_ports(1)[0]}', brokers=broker,
                                           topic='auth.changes', secret_env='TEST_AUTH_SECRET')))
    common.update(ACCOUNT_PROJECTION_CONFIG=str(feed_config), TEST_AUTH_SECRET=secrets.token_hex(32))
    alternate = root / 'alternate.json'
    alternate.write_text(json.dumps(dict(json.loads(feed_config.read_text()),grpc=f'127.0.0.1:{free_ports(1)[0]}')))
    client = root / 'client.json'
    client.write_text(json.dumps(dict(grpc=json.loads(feed_config.read_text())["grpc"],
                                      alternates=[json.loads(alternate.read_text())["grpc"]])))
    gateway_config = dict(common, ACCOUNT_PROJECTION_CONFIG=str(client))
    del gateway_config["TEST_AUTH_SECRET"]
    gateway_config["EXCHANGE_ADMIN_TOKEN"] = secrets.token_hex(32)
    maintenance = root / 'maintenance.json'
    maintenance.write_text(json.dumps(dict(instance_id='test-account')))
    peers.update(ACCOUNT_MAINTENANCE_CONFIG=str(maintenance))
    active = root / 'active'
    active.write_text(peers['TEST_GW7'])
    def start_primary():
        return env.launch('account-service', ACCOUNT_TIER_RULES=rules, **common, **control, **provider, ACCOUNT_TOTP_KEY=totp_key, **peers, ACCOUNT_HOST='127.0.0.1',
                         ACCOUNT_PORT=env.internal.split(':')[1], ACCOUNT_DEMO_FUNDS='1')
    account = start_primary()
    first_gateway = env.launch('gateway', **gateway_config, **control, GATEWAY_ADDR=env.public, GATEWAY_ID='7', GATEWAY_ACCOUNT_TOKEN_FILE=str(active),
               GATEWAY_ACCOUNT_URL='http://' + env.internal, GATEWAY_AERON_SPIN='false',
               GATEWAY_OMS_MGMT_TARGETS=f'127.0.0.1:{management}')
    wait(lambda: http.open('http://' + env.public + '/health', timeout=1).status == 200)
    second = f'127.0.0.1:{free_ports(1)[0]}'
    assert second != env.public
    second_gateway = env.launch('gateway', **gateway_config, **control, GATEWAY_ADDR=second, GATEWAY_ID='8', GATEWAY_ACCOUNT_TOKEN=peers['TEST_GW8'],
               GATEWAY_ACCOUNT_URL='http://' + env.internal, GATEWAY_AERON_SPIN='false',
               GATEWAY_OMS_MGMT_TARGETS=f'127.0.0.1:{management}')
    base = 'http://' + env.public
    for addr in [env.internal, env.public, second]:
        wait(lambda: http.open('http://' + addr + '/health', timeout=1).status == 200)

    for headers in [{}, {'X-LX-Gateway':'7','X-LX-Credential':peers['TEST_GW8']}]:
        try:
            http.open(Request('http://' + env.internal + '/api/auth/history', headers=headers))
            raise AssertionError('unauthorized direct request accepted')
        except HTTPError as err:
            assert err.code == 403
    assert first_gateway.poll() is None and second_gateway.poll() is None

    def call(method, path, data=None, token=None, expected=200, device=None, operation=None, signed=None, alternate=False):
        headers = {'Content-Type': 'application/json', 'X-Real-IP': '192.0.2.9'}
        if signed:
            headers.update(signed)
        if operation:
            headers['Idempotency-Key'] = operation
        if device:
            headers['User-Agent'] = device
        if token:
            headers['Authorization'] = 'Bearer ' + token
        req = Request(("http://" + second if alternate else base) + '/api/pri/v1/' + path, method=method, headers=headers,
                      data=None if data is None else json.dumps(data).encode())
        try:
            res = http.open(req, timeout=10)
        except HTTPError as exc:
            res = exc
        with res:
            assert res.status == expected, (method, path, res.status, expected)
            body = res.read()
            return json.loads(body) if body else None

    def internal(gateway_secret):
        req = Request('http://' + env.internal + '/internal/v1/account/maintenance',
                      headers={'Authorization':'Bearer '+control['ACCOUNT_ADMIN_TOKEN'],
                               'X-LX-Gateway':'7','X-LX-Credential':gateway_secret})
        try:
            with http.open(req, timeout=2) as r:
                return r.status
        except HTTPError as err:
            return err.code
    replacement = root / 'replacement'
    replacement.write_text(secrets.token_hex(32))
    newer = replacement.read_text()
    trust.write_text(json.dumps({'7':{'1':'TEST_GW7','2':'file:'+str(replacement)},'8':'TEST_GW8'}))
    wait(lambda: internal(newer)==200)
    assert internal(peers['TEST_GW7'])==200
    active.write_text(newer)
    time.sleep(1.2)
    trust.write_text(json.dumps({'7':{'2':'file:'+str(replacement)},'8':'TEST_GW8'}))
    wait(lambda: internal(peers['TEST_GW7'])==403)
    assert internal(newer)==200
    print('Overlapping credential reload and withdrawal passed',flush=True)

    credentials = dict(email='account@test.invalid', password='Account-Valid-949!')
    sql('ALTER TABLE accounts ADD CONSTRAINT fail_wallet CHECK (false) NOT VALID')
    call('POST', 'auth/register', credentials, expected=500)
    assert sql("SELECT count(*) FROM users WHERE email='account@test.invalid'") == '0'
    sql('ALTER TABLE accounts DROP CONSTRAINT fail_wallet')
    registration = dict(credentials, login='Alice', phone='+1 555 123 4567', operation_id='create-alice')
    user = call('POST', 'auth/register', registration, expected=201)
    replay = call('POST', 'auth/register', registration)
    assert replay == {'account_id': str(user['user']['id']), 'replayed': True}
    call('POST', 'auth/register', dict(registration, login='not-alice'), expected=409)
    token = user['token']
    uid = user['user']['id']
    assert user['user']['registration_ip'] == '127.0.0.1'
    assert 'password_hash' not in user['user']
    sql(f"UPDATE account_sessions SET last_seen=now()-interval '31 minutes' WHERE user_id={uid}")
    call('GET','orders',token=token,expected=401)
    stale = Ws('127.0.0.1',int(second.split(':')[1]))
    with closing(stale.sock):
        stale.send_text(json.dumps(dict(type='auth',token=token)))
        assert stale.wait_for({1,2})[0]==2
    sql(f"UPDATE account_sessions SET last_seen=now(),security_version=security_version+1 WHERE user_id={uid}")
    call('GET','orders',token=token,expected=401)
    sql(f"UPDATE account_sessions SET security_version=security_version-1 WHERE user_id={uid}")
    print("Idle and stale-version sessions denied before admission",flush=True)
    assert sql(f'SELECT balance_atoms FROM accounts WHERE user_id={uid}') == '1000000000000'
    call('POST', 'auth/register', credentials, expected=409)
    call('GET', 'user/profile', expected=401)
    call('GET', 'admin/config', token=token, expected=404)
    assert call('GET', 'user/profile', token=token)['id'] == uid
    assert call('PATCH', 'user/profile', {'full_name': 'Demo'}, token)['full_name'] == 'Demo'
    assert call('POST', 'kyc', {'full_name': 'Demo'}, token)['kyc_status'] == 'PENDING'
    assert call('POST', 'auth/refresh', token=token)['token']
    print('Account registration rollback, IP, profile, KYC and refresh passed', flush=True)
    transfer_to_trading(base, token, 100000000000)
    order = dict(symbol='BTC_USDT', side='buy', margin_mode='cross', order_type='gtc', price='100', quantity='1')
    order_id = int(call('POST', 'orders', order, token)['order_id'])
    wait(lambda: sql(f"SELECT status FROM orders WHERE id={order_id} AND user_id={uid}") == '2')
    other = call('POST', 'auth/register', dict(credentials, email='ws@test.invalid'), expected=201)
    ws = Ws('127.0.0.1', int(env.public.split(':')[1]))
    with closing(ws.sock):
        ws.send_text(json.dumps(dict(type='auth', token=other['token'])))
        assert ws.wait_for({1, 2})[0] == 1
        transfer_to_trading(base, other['token'], 100000000000)
        ws.send_text(json.dumps(dict(order, type='place_order', client_order_id='firstws')))
        pending = {5, 6}
        while pending:
            reply = ws.wait_for(pending | {4, 13})[0]
            assert reply in pending, reply
            pending.remove(reply)
    wait(lambda: sql("SELECT status FROM orders WHERE client_order_id='firstws' AND user_id=" +
                     str(other['user']['id'])) == '2')
    print('First funded REST and WebSocket orders passed', flush=True)
    public_keys.verify(root, call, token, other["token"], credentials["password"], order, int(env.public.split(":")[1]), sql)
    child_token = trading_directory.verify(call, sql, uid, token, other['token'], int(second.split(':')[1]), order)
    administration.verify_coins(call,sql,uid,token,child_token)
    administration.verify(base, control['ACCOUNT_ADMIN_TOKEN'], token, uid, sql, call, int(second.split(':')[1]))
    import oms_controls
    def restart_oms():
        stop(oms)
        replacement = env.launch('oms', **oms_config)
        wait(lambda: any(m['fresh'] for m in json.load(http.open(probe, timeout=1))['marks']))
        assert replacement.poll() is None

    oms_controls.verify(base, gateway_config["EXCHANGE_ADMIN_TOKEN"], call, sql, uid, token, other["token"], order, restart_oms)
    login = dict(login='ALICE', password=credentials['password'])
    other_session = call('POST', 'auth/login', login)
    sessions = call('GET', 'auth/sessions', token=token)['sessions']
    assert len(sessions) == 2 and sum(x['current'] for x in sessions) == 1
    assert not any('sid' in x for x in sessions)
    proof = dict(password=credentials['password'])
    revoke = dict(proof, device_id=other_session['device_id'])
    call('POST', 'auth/sessions/revoke', revoke, other['token'], 404)
    ws = Ws('127.0.0.1', int(env.public.split(':')[1]))
    with closing(ws.sock):
        ws.send_text(json.dumps(dict(type='auth', token=other_session['token'])))
        assert ws.wait_for({1, 2})[0] == 1
        call('POST', 'auth/sessions/revoke', revoke, token, 204)
        call('POST', 'auth/refresh', token=other_session['token'], expected=401)
        ws.sock.settimeout(5)
        assert ws.sock.recv(1) == b''
    call('GET', 'orders', token=other_session['token'], expected=401)
    extra = call('POST', 'auth/login', login)
    call('POST', 'auth/sessions/revoke-others', proof, token, 204)
    call('GET', 'user/profile', token=extra['token'], expected=401)
    current = call('GET', 'auth/sessions', token=token)['sessions']
    assert len(current) == 1 and current[0]['current']
    print('Idempotent registration, session isolation and live WS revocation passed', flush=True)
    new = dict(credentials, password='Replaced-Secret-013!')
    call('PATCH', 'user/password', dict(current_password=credentials['password'], new_password=new['password']), token)
    call('POST', 'auth/refresh', token=child_token, expected=401)
    call('POST', 'auth/login', credentials, expected=401)
    call('POST', 'auth/refresh', token=token, expected=401)
    fresh = call('POST', 'auth/login', new)
    assert fresh['user']['id'] == uid
    call('POST', 'auth/logout', token=fresh['token'], expected=204)
    call('POST', 'auth/refresh', token=fresh['token'], expected=401)
    fresh = call('POST', 'auth/login', new)
    call('POST', 'auth/logout-all', dict(password=new['password']), fresh['token'], 204)
    call('GET', 'user/profile', token=fresh['token'], expected=401)
    for _ in range(5):
        call('POST', 'auth/login', credentials, expected=401)
    call('POST', 'auth/login', new, expected=401)
    assert sql(f"SELECT locked_until>now() FROM users WHERE id={uid}") == 't'
    sql(f"UPDATE users SET locked_until=now()-interval '1 second' WHERE id={uid}")
    assert call('POST', 'auth/login', new)['user']['id'] == uid
    credential, (mfa_uid, seed, password) = email_provider.verify(call, sql, messages, private, int(env.public.split(':')[1]))
    assert first_gateway.poll() is None and second_gateway.poll() is None
    assert sql("SELECT mode FROM account_service_controls WHERE instance_id='test-account'")=='RUNNING'
    assert int(sql("SELECT count(*) FROM account_security_events"))>0
    assert sql("SELECT count(*) FROM account_security_events_default")=='0'
    wait(lambda: sql("SELECT count(*) FROM account_auth_outbox WHERE published_at IS NULL")=='0')
    import account_operations
    account_operations.archive(root,env,sql)
    test_login=call('POST','auth/login',new)
    account_operations.observe(env,control["ACCOUNT_ADMIN_TOKEN"],second,active,sql,test_login['token'],uid)
    account=account_operations.replicas(root,env,common,peers,control,totp_key,newer,account,start_primary,sql,uid,test_login["token"])
    final=call('POST','auth/login',new)
    ws=Ws('127.0.0.1',int(second.split(':')[1]))
    with closing(ws.sock):
        ws.send_text(json.dumps(dict(type='auth',token=final['token'])))
        assert ws.wait_for({1,2})[0]==1
        stop(account)
        started=time.monotonic()
        ws.sock.settimeout(8)
        assert ws.sock.recv(1)==b''
        elapsed=time.monotonic()-started
        assert 3<elapsed<6.5,elapsed
        print("Loss of both gRPC endpoints closed the active socket after",round(elapsed,3),"s",flush=True)
    call('POST', 'auth/login', new, expected=502)
    print('Password, login and no OMS fallback passed', flush=True)
    no_mail = env.launch('account-service', **common, **dict(provider, ACCOUNT_MAIL_FROM=''),
               ACCOUNT_TOTP_KEY=totp_key, **peers, ACCOUNT_HOST='127.0.0.1',
               ACCOUNT_PORT=env.internal.split(':')[1])
    wait(lambda: http.open('http://' + env.internal + '/health', timeout=1).status == 200)
    time.sleep(.5)
    sql(f"UPDATE users SET email_verified_at=now() WHERE id={uid}")
    error = call('POST', 'auth/login', new, expected=503, device='new-browser-without-mail')
    assert error['code'] == 'login_email_unavailable'
    assert call('POST', 'auth/login', new)['user']['id'] == uid
    identity = dict(sub='first-False', email='first-False@gmail.com')
    error = call('POST', 'auth/google', credential(**identity), expected=503, device='new-browser-without-mail')
    assert error['code'] == 'login_email_unavailable'
    from second_factor import pin
    identity = dict(sub='first-True', email='first-True@gmail.com')
    mfa = 'auth/login/mfa'
    for path, data, dev in [('auth/google', credential(**identity), 'new-google'),
                            ('auth/login', dict(email=identity['email'], password=password), 'new-password')]:
        challenge = call('POST', path, data, device=dev)
        assert challenge['factor'] == 'totp' and 'token' not in challenge
        ticket = challenge['ticket']
        call('POST', mfa, dict(ticket=ticket, code=''), device=dev, expected=401)
        call('POST', mfa, dict(ticket=ticket, code='TEST1-TEST2'), device=dev, expected=503)
        assert sql(f"SELECT count(*) FROM account_known_devices WHERE user_id={mfa_uid} AND summary='{dev}'") == '0'
        sql(f"UPDATE account_totp SET last_step=-1 WHERE user_id={mfa_uid}")
        proof = dict(ticket=ticket, code=pin(seed))
        call('POST', mfa, proof, device='different-browser', expected=401)
        assert call('POST', mfa, proof, device=dev, alternate=True)['account_id'] == mfa_uid
        call('POST', mfa, proof, device=dev, expected=401)
        for table in ('account_known_devices', 'account_sessions'):
            assert sql(f"SELECT count(*) FROM {table} WHERE user_id={mfa_uid} AND summary='{dev}' AND source<>''") == '1'
    assert sql(f"SELECT count(*) FROM account_notices WHERE user_id={mfa_uid} AND kind='login_new_device'") != '0'
    known = call('POST', 'auth/google', credential(**identity))
    assert known['factor'] == 'totp' and 'token' not in known
    print('New device Google and password TOTP without mail, recovery and email protections passed', flush=True)
    stop(no_mail)
    import account_security
    account_security.verify(root, env, call, sql, dict(common, **peers), totp_key, mfa_uid, seed)

    import subprocess
    day = sql("SELECT (now() at time zone 'UTC')::date")
    audit = subprocess.check_output(['docker', 'exec', '-i', env.pg, 'psql', '-X', '-q', '-U', 'postgres',
                                     '-v', 'ON_ERROR_STOP=1', '-v', 'day='+day],
                                    input=(Path(__file__).resolve().parents[3]/'scripts/export-account-audit.sql').read_bytes())
    assert audit.startswith(b'id,actor_user_id,') and b'login_ok' in audit


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        root = Path(tmp)
        env = setup(stack, root)
        run(root, env, lambda query: docker('exec', env.pg, 'psql', '-U', 'postgres',
                                            '-v', 'ON_ERROR_STOP=1', '-Atc', query))
