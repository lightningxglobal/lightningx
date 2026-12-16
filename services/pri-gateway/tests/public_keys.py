"""Exercise client-generated Ed25519 keys against the private gateway."""
from base64 import b64encode
from contextlib import closing
from datetime import datetime, timezone
import json
from statistics import median
from subprocess import check_output
from time import perf_counter_ns

from check_ws_login_after_account_register import Ws
from second_factor import pin


def key_authenticator(call, sql, token, password, uid):
    # Isolated fixture: enable a real encrypted seed without changing withdrawal cooldowns.
    sql(f"UPDATE users SET email_verified_at=now() WHERE id={uid}")
    seed = call('POST', 'auth/totp/enroll', dict(password=password), token)['seed']
    sql(f"UPDATE account_totp SET enabled=true WHERE user_id={uid}")

    def next_code():
        sql(f"UPDATE account_totp SET last_step=-1 WHERE user_id={uid}")
        return pin(seed)
    return next_code


def verify(root, call, token, stranger, password, order, port, sql):
    uid = int(call('GET', 'user/profile', token=token)['id'])
    unbound = dict(public_key=b64encode(bytes(range(32))).decode(), scope=['read'], password=password, totp='123456')
    call('POST', 'api-keys', unbound, token, 401, operation='unbound')
    next_code = key_authenticator(call, sql, token, password, uid)
    private = root / 'private.pem'
    payload = root / 'signed.bin'

    def create(scopes, op, ip='127.0.0.1/32'):
        check_output(['openssl', 'genpkey', '-algorithm', 'ED25519', '-out', private])
        public = check_output(['openssl', 'pkey', '-in', private, '-pubout', '-outform', 'DER'])[-32:]
        data = dict(public_key=b64encode(public).decode(), scope=scopes, password=password, ip_allowlist=[ip])
        call('POST', 'api-keys', data, token, 401, operation=op)
        data['totp'] = next_code()
        result = call('POST', 'api-keys', data, token, operation=op)
        call('DELETE', 'api-keys?key_id=' + result['key_id'], dict(totp=data['totp']), token, 401, alternate=True)
        assert call('POST', 'api-keys', data, token, operation=op) == result
        assert len(result['key_id']) == 24 and len(result['public_key_fingerprint']) == 32
        assert result in call('GET', 'api-keys', token=token)['keys']
        return result['key_id']

    def sign(path, method='GET', data=None):
        stamp = datetime.now(timezone.utc).isoformat(timespec='milliseconds').replace('+00:00', 'Z')
        payload.write_text(f'{stamp}\n{method}\n/api/pri/v1/{path}\n' + (json.dumps(data) if data else ''))
        sig = check_output(['openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', private, '-in', payload])
        return {'X-Access-Key': key, 'X-Access-Timestamp': stamp, 'X-Access-Sign': b64encode(sig).decode()}

    key = create(['read'], 'ip', '192.0.2.9/32')
    call('GET', 'orders', expected=401, signed=sign('orders'))
    key = create(['read'], 'readonly')
    signed = sign('orders')
    call('GET', 'orders?limit=2', expected=401, signed=signed)
    call('GET', 'orders', token=token, expected=401, signed=signed)
    call('GET', 'orders', signed=signed)
    call('GET', 'orders', expected=401, signed=signed, alternate=True)
    call('POST', 'orders', order, expected=403, signed=sign('orders', 'POST', order))
    call('POST', 'withdrawals', order, expected=403, signed=sign('withdrawals', 'POST', order))
    call('POST', 'transfers', order, expected=403, signed=sign('transfers', 'POST', order))
    samples = [[], []]
    for _ in range(20):
        for series, args in zip(samples, [dict(token=token), dict(signed=sign('orders'))]):
            started = perf_counter_ns()
            call('GET', 'orders', **args)
            series.append((perf_counter_ns() - started) // 1000)
    print('Debug REST orders p50 us JWT / signed (client signing excluded)', *map(median, samples), flush=True)
    ws = Ws('127.0.0.1', port)
    with closing(ws.sock):
        h = sign('ws')
        login = dict(op='login', api_key=key, timestamp=h['X-Access-Timestamp'], sign=h['X-Access-Sign'])
        for bad in [dict(login, signature='mixed'), dict(type='auth', token=token, sign='mixed')]:
            ws.send_text(json.dumps(bad))
            assert ws.wait_for({1, 2})[0] == 2
        ws.send_text(json.dumps(login))
        assert ws.wait_for({1, 2})[0] == 1
        ws.send_text(json.dumps(dict(order, type='place_order', client_order_id='no-trade')))
        assert ws.wait_for({4, 5, 6, 13})[0] in (4, 13)
        route = 'api-keys?key_id=' + key
        call('DELETE', route, {}, stranger, 404)
        call('DELETE', route, {}, token, 401)
        call('DELETE', route, dict(totp=next_code()), token)
        call('DELETE', route, {}, token)
        ws.sock.settimeout(5)
        assert ws.sock.recv(1) == b''
    call('GET', 'orders', expected=401, signed=sign('orders'))
    key = create(['transfer', 'read'], 'transfer')
    move = dict(direction='to_trading', amount='1', client_transfer_id='signed-test')
    assert call('POST', 'transfers', move, signed=sign('transfers', 'POST', move))['status'] in ('done', 'pending')
    sql(f"UPDATE account_public_keys SET expires_at=now()-interval '1 second' WHERE key_id='{key}'")
    call('GET', 'orders', expected=401, signed=sign('orders'))
    child = call('POST', 'subaccounts', dict(label='Hedge'), token, operation='create-child')
    token = call('POST', 'auth/refresh', dict(account_id=child['account_id']), token)['token']
    key = create(['trade', 'read'], 'trade')
    assert call('GET', 'api-keys', token=token)['keys'][0]['account_id'] == child['account_id']
    call('GET', 'orders', signed=sign('orders'))
    token = call('POST', 'auth/refresh', dict(account_id=call('GET','subaccounts',token=token)['accounts'][0]['account_id']),token)['token']
    key = create(['trade', 'read'], 'main-trade')
    assert call('POST', 'orders', order, signed=sign('orders', 'POST', order))['order_id']
    sql(f"DELETE FROM account_totp WHERE user_id={uid}")
    sql(f"UPDATE users SET email_verified_at=NULL WHERE id={uid}")
    call('DELETE', 'api-keys?key_id=' + key, dict(totp='123456'), token, 401)
    print('API key TOTP required for every scope, cross-gateway replay denied', flush=True)
    print('Ed25519 REST, scope, peer IP, replay, WS and revocation passed', flush=True)
