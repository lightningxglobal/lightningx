"""Account upgrade against disposable PG and two private gateways."""
from base64 import urlsafe_b64encode
from hashlib import pbkdf2_hmac, sha256
import json
import re
import secrets
from subprocess import check_output

from catalog_fixture import http, wait
from second_factor import pin

ORIGIN = 'http://localhost:5174'


def encode(data):
    return urlsafe_b64encode(data).rstrip(b'=').decode()


class LocalAuthenticator:
    """Minimal ES256 resident credential with none attestation for the test RP."""
    def __init__(self, root):
        self.path = root / 'test-credential.pem'
        check_output(['openssl', 'genpkey', '-algorithm', 'EC', '-pkeyopt',
                      'ec_paramgen_curve:P-256', '-out', self.path])
        self.ident = secrets.token_bytes(32)

    def respond(self, challenge, register=False):
        options = challenge['options']['publicKey']
        kind = 'webauthn.create' if register else 'webauthn.get'
        data = json.dumps(dict(type=kind, origin=ORIGIN, challenge=options['challenge'])).encode()
        rp = sha256(b'localhost').digest()
        if register:
            self.handle = options['user']['id']
            assert options['authenticatorSelection']['residentKey'] == 'required'
            pub = check_output(['openssl', 'pkey', '-in', self.path, '-pubout', '-outform', 'DER'])[-64:]
            cose = bytes.fromhex('a5010203262001215820') + pub[:32] + b'\x22\x58\x20' + pub[32:]
            auth = rp + b'\x45' + bytes(20) + b'\x00\x20' + self.ident + cose
            attestation = b'\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58' + bytes([len(auth)]) + auth
            response = dict(attestationObject=encode(attestation))
        else:
            auth = rp + b'\x05\x00\x00\x00\x01'
            signature = check_output(['openssl', 'dgst', '-sha256', '-sign', self.path],
                                     input=auth + sha256(data).digest())
            response = dict(authenticatorData=encode(auth), signature=encode(signature), userHandle=self.handle)
        response['clientDataJSON'] = encode(data)
        credential = dict(type='public-key', id=encode(self.ident), rawId=encode(self.ident),
                          response=response, clientExtensionResults={})
        return dict(ticket=challenge['ticket'], credential=credential)


def verify_phrase(call, sql, box, user, email):
    uid, token = user['user']['id'], user['token']
    path = 'auth/anti-phishing'

    def set_phrase(value, operation):
        data = dict(password='Verified-123', phrase=value)
        assert call('PUT', path, data, token, operation=operation)['phrase'] == value
        assert call('GET', path, token=token, alternate=True)['phrase'] == value

    def mail_contains(title, footer):
        def delivered():
            for entry in box.glob('*.json'):
                try:
                    m = json.loads(entry.read_text())
                except json.JSONDecodeError:
                    continue  # The capture writer can still be flushing the file.
                if m['to'] == email and m['subject'] == 'LightningX ' + title:
                    lines = [s for s in m['text'].splitlines() if s.startswith('Anti-phishing phrase:')]
                    assert lines == (['Anti-phishing phrase: ' + footer] if footer else [])
                    return True
            return False
        wait(delivered)

    set_phrase('Blue-Ocean', 'setup')
    set_phrase('Blue-Ocean', 'setup')
    assert sql(f"SELECT count(*) FROM account_event_history WHERE actor_user_id={uid} AND action='anti_phishing_changed'") == '1'
    call('POST', 'auth/password/reset/request', dict(email=email))
    mail_contains('Password reset', 'Blue-Ocean')
    set_phrase('Blue-River', 'change')
    call('POST', 'auth/email/otp/send', dict(action='email_change'), token)
    mail_contains('Change email', 'Blue-River')
    set_phrase('', 'disable')
    call('POST', 'auth/email/otp/send', dict(action='passkey_add'), token)
    mail_contains('Add a passkey', '')
    print('Anti-phishing setup, replay, reset, change and removal passed', flush=True)


def verify(root, env, call, sql, common, key, uid, seed):
    box = root / 'capture'
    box.mkdir(mode=0o700)
    mail, ring = root / 'mail.json', root / 'ring.json'
    mail.write_text(json.dumps(dict(mail=dict(provider='capture', directory=str(box)))))
    ring.write_text(json.dumps(dict(active=2, keys={'1': 'ACCOUNT_TOTP_KEY', '2': 'V2_KEY'})))
    previous_step = sql(f'SELECT last_step FROM account_totp WHERE user_id={uid}')
    env.launch('account-service', **common, ACCOUNT_HOST='127.0.0.1', ACCOUNT_PORT=env.internal.split(':')[1],
               ACCOUNT_MAIL_CONFIG=str(mail), EXCHANGE_ENV='test', ACCOUNT_WEBAUTHN_ORIGIN=ORIGIN,
               ACCOUNT_TOTP_KEY=key, ACCOUNT_TOTP_CONFIG=str(ring), V2_KEY=secrets.token_hex(32))
    base = 'http://' + env.internal
    wait(lambda: http.open(base + '/health', timeout=1).status == 200)
    wait(lambda: sql(f'SELECT key_version FROM account_totp WHERE user_id={uid}') == '2')
    assert sql(f'SELECT last_step FROM account_totp WHERE user_id={uid}') == previous_step
    email = 'capture@test.invalid'
    call('POST', 'auth/register', dict(email=email, password='12345678'), expected=400)
    user = call('POST', 'auth/register', dict(email=email, password='Verified-123'), expected=201)
    call('PATCH', 'user/password', dict(current_password='Verified-123', new_password='12345678'), user['token'], 400)
    call('POST', 'auth/email/verify/send', {}, user['token'])
    call('POST', 'auth/email/verify/send', {}, user['token'], 429)
    msg = next(m for f in box.glob('*.json') if (m := json.loads(f.read_text()))['to'] == email)
    assert all(f.stat().st_mode & 0o777 == 0o600 for f in box.iterdir())
    code = re.search(r'\b\d{6}\b', msg['text']).group()
    call('POST', 'auth/email/verify/confirm', dict(code=code), user['token'])
    metrics = http.open(base + '/metrics').read().decode()
    assert 'account_mail_rate_limited_total 1\n' in metrics and email not in metrics
    assert re.search(r'account_mail_sent_total [1-9]', metrics)
    # Simulate a failed provider without network access and a delayed notice.
    another = call('POST', 'auth/register', dict(email='unavailable@test.invalid', password='Verified-123'), expected=201)
    offline = root / 'offline'
    box.rename(offline)
    try:
        call('POST', 'auth/email/verify/send', {}, another['token'], expected=503)
    finally:
        offline.rename(box)
    sql(f"""INSERT INTO account_notices(user_id,address,kind,phrase,created_at,next_attempt)
            VALUES({uid},'fixture@test.invalid','password_changed','',now()-interval '5 minutes',now()+interval '1 hour')""")
    stats = dict(line.split() for line in http.open(base + '/metrics').read().decode().splitlines())
    assert int(stats['account_mail_failed_total']) >= 1
    assert int(stats['account_notice_oldest_seconds']) >= 300 and int(stats['account_notice_pending']) >= 1
    print('Password policy, local delivery, failed delivery, throttling and backlog metrics passed', flush=True)

    verify_phrase(call, sql, box, user, email)
    for _ in range(3):
        call('POST', 'auth/login', dict(email=email, password='Incorrect-123'), expected=401)
    events = call('GET', 'auth/history', token=user['token'])['events']
    assert events[0]['action'] == 'login_failed' and events[0]['risk']['repeated_failures']
    assert not events[1]['risk']['repeated_failures']

    def otp():
        sql(f'UPDATE account_totp SET last_step=-1 WHERE user_id={uid}')
        return pin(seed)

    def complete(ticket):
        assert ticket['factor'] == 'totp' and 'token' not in ticket
        return call('POST', 'auth/login/mfa', dict(ticket=ticket['ticket'], code=otp()))['token']

    salt = secrets.token_bytes(16)
    digest = pbkdf2_hmac('sha256', b'12345678', salt, 600000).hex()
    sql(f"UPDATE users SET password_hash='pbkdf2-sha256:600000:{salt.hex()}:{digest}' WHERE id={uid}")
    token = complete(call('POST', 'auth/login', dict(email='first-True@gmail.com', password='12345678')))
    assert sql(f"SELECT password_hash LIKE '$argon2id$%' FROM users WHERE id={uid}") == 't'
    print('Legacy password migration and rotated TOTP passed', flush=True)
    history = call('GET', 'auth/history', token=token)['events']
    assert any(e['action']=='login_mfa' and e['risk']['new_device'] for e in history)
    proof = dict(password='12345678', phrase='River')
    call('PUT', 'auth/anti-phishing', proof, token, 401, operation='require-totp')
    call('PUT', 'auth/anti-phishing', dict(proof, totp=otp()), token, operation='require-totp')
    auth = LocalAuthenticator(root)
    keys = 'auth/passkeys'
    start = call('POST', keys + '/register/start', {}, token)
    body = auth.respond(start, register=True)
    call('POST', keys + '/register/finish', dict(body, code=otp(), name='Personal device'), token, alternate=True)
    row = call('GET', keys, token=token)['keys'][0]
    assert row['name']=='Personal device' and row['last_used'] is None
    key_id = row['id']
    call('PATCH', keys, dict(id=key_id,name='x'*65), token, 400)
    call('PATCH', keys, dict(id=key_id,name='Other device'), user['token'],404)
    call('PATCH', keys, dict(id=key_id,name='Office laptop'), token, alternate=True)
    assertion = auth.respond(call('POST', keys + '/login/start', {}))
    finish = keys + '/login/finish'
    frozen = auth.respond(call('POST', keys + '/login/start', {}))
    sql(f'UPDATE users SET self_frozen=true WHERE id={uid}')
    call('POST', finish, frozen, expected=401)
    sql(f'UPDATE users SET self_frozen=false WHERE id={uid}')
    call('POST', finish, assertion, device='different', expected=401)
    token = complete(call('POST', finish, assertion, alternate=True))
    call('POST', finish, assertion, expected=401)
    row = call('GET', keys, token=token)['keys'][0]
    assert row['name']=='Office laptop' and row['last_used']
    call('DELETE', keys, dict(id=key_id, code=otp()), token)
    assert call('GET', keys, token=token)['keys'] == []
    events = call('GET', 'auth/history', token=token)['events']
    assert {'passkey_added', 'passkey_removed', 'passkey_renamed'} <= {e['action'] for e in events}
    assert all(int(e['id']) < int(events[0]['id']) for e in call(
        'GET', 'auth/history?before=' + events[0]['id'], token=token)['events'])
    print('Passkey enrollment, MFA, replay rejection, removal and account history passed', flush=True)
