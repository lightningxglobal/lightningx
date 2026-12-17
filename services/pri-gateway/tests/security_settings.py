"""Account security controls through the real private gateway."""

from contextlib import closing
import json
from check_ws_login_after_account_register import Ws
from catalog_fixture import wait


def verify_settings(call, sql, messages, email, password, uid, port):
    proof = dict(password=password)
    login = dict(proof, email=email)
    token = call('POST', 'auth/login', login)['token']

    def code(target):
        dest, value = messages.get(timeout=5)
        assert target == dest and len(value) == 6
        return value

    prefs = 'auth/notifications'
    result = call('GET', prefs, token=token)['prefs']
    assert len([x for x in result if x['can_disable']]) == 2
    call('PUT', prefs, dict(prefs=dict(password_reset=False)), token, 400)
    call('PUT', prefs, dict(prefs=dict(login_new_device=False)), token)
    assert not next(x for x in call('GET', prefs, token=token)['prefs'] if x['kind']=='login_new_device')['enabled']
    phrase = 'auth/anti-phishing'
    call('PUT', phrase, dict(proof, phrase='SafeFixture'), token, operation='phrase')
    assert call('GET', phrase, token=token)['phrase'] == 'SafeFixture'
    addresses = 'auth/withdrawal-addresses'
    data = dict(proof, network='test', address='CaseSensitive', label='fixture')
    address = call('POST', addresses, data, token, operation='add')['id']
    assert call('POST', addresses, data, token, operation='add')['id'] == address
    call('POST', addresses, dict(data, label='other'), token, 409, operation='add')
    saved = call('GET', addresses, token=token)['addresses']
    assert len(saved)==1 and saved[0]['network']=='TEST'
    assert sql(f"SELECT available_at>now() FROM withdrawal_addresses WHERE id={address}") == 't'
    call('DELETE', addresses+'/'+address, {}, token, operation='remove')
    assert call('GET', addresses, token=token)['addresses'][0]['removed_at']
    sql(f"""INSERT INTO withdrawal_addresses(user_id,network,address,label,removed_at)
        SELECT {uid},'TEST',i::text,'',now() FROM generate_series(1,199) AS i""")
    call('POST', addresses, data, token, 429, operation='over-limit')
    assert len(call('GET', addresses, token=token)['addresses']) == 200
    call('POST', 'auth/freeze', proof, token)
    call('GET', 'user/profile', token=token, expected=401)
    call('POST', 'auth/login', login, expected=401)
    request = 'auth/unfreeze/request'
    confirm = 'auth/unfreeze/confirm'
    for name in ['unknown@example.invalid', email]:
        assert call('POST', request, dict(email=name)) == {'accepted': True}
    unlock = dict(login, email_code=code(email))
    sql(f"UPDATE users SET admin_frozen=true WHERE id={uid}")
    call('POST', confirm, unlock, expected=401)
    sql(f"UPDATE users SET admin_frozen=false WHERE id={uid}")
    call('POST', confirm, unlock)
    call('POST', confirm, unlock, expected=401)
    call('POST', 'auth/refresh', {}, token, 401)
    token = call('POST', 'auth/login', login)['token']

    def ready():
        try:
            call('GET', 'orders', token=token)
            return True
        except AssertionError as err:
            if err.args[0] != ('GET','orders',401,200):
                raise
            return False
    wait(ready)
    call('POST', 'auth/email/otp/send', dict(action='email_change'), token)
    dest = 'changed@example.invalid'
    call('POST', 'auth/email/change', dict(proof, new_email=dest, email_code=code(email)), token)
    call('POST', 'auth/login', login, expected=401)
    call('POST', 'auth/refresh', {}, token, 401)
    token = call('POST', 'auth/login', dict(proof,email=dest))['token']
    call('GET', 'orders', token=token)
    ws = Ws('127.0.0.1', port)
    with closing(ws.sock):
        ws.send_text(json.dumps(dict(type='auth', token=token)))
        assert ws.wait_for({1, 2})[0] == 1
        ws.send_text(json.dumps(dict(type='place_order', symbol='BTC_USDT', side='buy',
                                     price='100', quantity='1', margin_mode='cross', order_type='gtc')))
        assert b'email verification required' in ws.wait_for({5, 6, 13})
    for path in ['orders','transfers','withdrawals']:
        call('POST', path, {}, token, 403)
    call('POST', 'auth/email/change', dict(proof, new_email=email), token, 409)
    call('POST', 'auth/email/verify/send', {}, token)
    call('POST', 'auth/email/verify/confirm', dict(code=code(dest)), token)
    renewed = call('POST', 'auth/refresh', {}, token)['token']
    assert call('GET', 'user/profile', token=renewed)['email_verified']
    invalid = dict(asset='USDT', chain='fixture', to_address='test-only', amount='0')
    assert call('POST', 'withdrawals', invalid, renewed, 400)['error'] == 'invalid_amount'
    # The previous verified email receives the change notice, even after the new email is verified.
    def delivered():
        while not messages.notices.empty():
            target, text = messages.notices.get_nowait()
            if target == email and 'email changed' in text:
                assert 'SafeFixture' in text
                return True
        return False
    wait(delivered)
    print('Preferences, notices, address book, self-freeze, admin guard and email change passed', flush=True)
