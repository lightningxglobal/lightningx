"""Local Google signing keys and mail sink. Requires a debug account-service."""
import base64
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from queue import Queue
import subprocess
from threading import Thread
import time


def encode(data):
    return base64.urlsafe_b64encode(data).rstrip(b'=').decode()


@contextmanager
def provider(root):
    private = str(root / 'google.pem')
    subprocess.run(['openssl', 'genrsa', '-out', private, '2048'], check=True)
    modulus = subprocess.check_output(['openssl', 'rsa', '-in', private, '-noout', '-modulus'])
    key = dict(kty='RSA', kid='local', alg='RS256', e='AQAB',
               n=encode(bytes.fromhex(modulus.decode().split('=')[1])))
    messages = Queue()
    messages.notices = Queue()

    class Sink(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            assert self.path == '/certs'
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(dict(keys=[key])).encode())

        def do_POST(self):
            assert self.path == '/emails' and self.headers['Authorization'] == 'Bearer fixture'
            msg = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            if msg['subject'] == 'LightningX security notice':
                messages.notices.put((msg['to'][0], msg['text']))
            else:
                if msg['subject'] == 'LightningX Email verification':
                    assert 'Anti-phishing phrase:' not in msg['text']
                messages.put((msg['to'][0], msg['text'].splitlines()[2]))
            self.send_response(200)
            self.end_headers()

    with HTTPServer(('127.0.0.1', 0), Sink) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield dict(EXCHANGE_ENV='test', GOOGLE_CLIENT_ID='local-client', RESEND_API_KEY='fixture',
                       ACCOUNT_MAIL_FROM='test@example.invalid',
                       ACCOUNT_TEST_PROVIDER_PORT=str(server.server_port)), messages, private
        finally:
            server.shutdown()
            thread.join()


def verify(call, sql, messages, private, port):
    google = 'auth/google'
    address = 'local-fixture@gmail.com'

    def credential(token=None, action=None, **overrides):
        suffix = '/totp' if action else '/link' if token else ''
        challenge = call('POST', google + suffix + '/nonce', dict(action=action) if suffix == '/totp' else {}, token)
        now = int(time.time())
        claims = dict(sub='subject', email=address, email_verified=True, nonce=challenge['nonce'],
                      iat=now, exp=now+300, iss='https://accounts.google.com', aud=challenge['client_id'])
        claims.update(overrides)
        data = encode(b'{"alg":"RS256","kid":"local"}') + '.' + encode(json.dumps(claims).encode())
        sig = subprocess.check_output(['openssl', 'dgst', '-sha256', '-sign', private], input=data.encode())
        return dict(credential=data+'.'+encode(sig), browser=challenge['browser'])

    for invalid in [dict(aud='wrong'), dict(exp=1), dict(email_verified=False), dict(iss='wrong'),
                    dict(email='test@example.invalid'), dict(nonce='wrong')]:
        call('POST', google, credential(**invalid), expected=401)
    valid = credential()
    call('POST', google, dict(valid, browser='0'*32), expected=401)
    result = call('POST', google, valid)
    call('POST', google, valid, expected=401)
    assert result['account_id'] == call('POST', google, credential())['account_id']
    profile = call('GET', 'user/profile', token=result['token'])
    assert profile['email_verified'] and profile['google_linked'] and not profile['password_set']
    email = 'registered-fixture@gmail.com'
    password = 'Only-Local-516!'
    registered = call('POST', 'auth/register', dict(email=email, password=password), expected=201)
    token = registered['token']
    alternate = dict(sub='other-sub', email=email)
    call('POST', google, credential(**alternate), expected=409)
    link = credential(token, **alternate)
    call('POST', google, link, expected=401)
    call('POST', google+'/link', dict(link, password='wrong'), token, 401)
    call('POST', google+'/link', dict(link, password=password), token)
    assert call('POST', google, credential(**alternate))['account_id'] == registered['account_id']
    from second_factor import verify_google_only, verify_first_password
    mfa_user = verify_first_password(call, sql, credential, messages)
    call('POST', 'auth/totp/enroll', dict(google=credential(token, 'enroll', **alternate)), token, 401)
    verify_google_only(call, sql, credential)
    assert messages.empty()
    print('Gmail signed login, registration, explicit linking and replay checks passed', flush=True)

    email = 'email@test.invalid'
    user = call('POST', 'auth/register', dict(email=email, password=password), expected=201)
    uid, token = user['account_id'], user['token']
    send, confirm = 'auth/email/verify/send', 'auth/email/verify/confirm'
    request, reset = 'auth/password/reset/request', 'auth/password/reset/confirm'
    for name in ['absent@test.invalid', email]:
        assert call('POST', request, dict(email=name)) == {'accepted': True}
    call('POST', send, {}, token)
    dest, code = messages.get(timeout=5)
    assert dest == email and len(code) == 6
    call('POST', send, {}, token, 429)
    for _ in range(5):
        call('POST', confirm, dict(code='wrong'), token, 400)
    call('POST', confirm, dict(code=code), token, 400)
    sql("UPDATE account_email_sends SET sent_at=now()-interval '61 seconds'")
    call('POST', send, {}, token, 429)
    sql(f"UPDATE account_email_codes SET expires_at=now(),locked_until=now() WHERE user_id={uid}")
    call('POST', send, {}, token)
    dest, code = messages.get(timeout=5)
    assert dest == email
    call('POST', confirm, dict(code=code), token)
    call('POST', confirm, dict(code=code), token, 400)
    assert call('GET', 'user/profile', token=token)['email_verified']
    assert call('POST', request, dict(email=email)) == {'accepted': True}
    dest, secret = messages.get(timeout=5)
    assert dest == email and len(secret) == 32
    new = 'Local-Replace-198!'
    body = dict(token=secret, new_password=new)
    sql(f"UPDATE account_email_codes SET expires_at=now() WHERE user_id={uid}")
    call('POST', reset, body, expected=400)
    sql("UPDATE account_email_sends SET sent_at=now()-interval '61 seconds'")
    call('POST', request, dict(email=email))
    dest, body['token'] = messages.get(timeout=5)
    assert dest == email and body['token'] != secret
    call('POST', reset, body)
    call('POST', reset, body, expected=400)
    call('POST', 'auth/refresh', {}, token, 401)
    call('POST', 'auth/login', dict(email=email, password=password), expected=401)
    assert call('POST', 'auth/login', dict(email=email, password=new))['account_id'] == uid
    assert sql(f"SELECT withdrawal_blocked_until>now() FROM users WHERE id={uid}") == 't'
    call('POST', request, dict(email=address))
    dest, secret = messages.get(timeout=5)
    assert dest == address
    call('POST', reset, dict(token=secret, new_password=new))
    local = call('POST', 'auth/login', dict(email=address, password=new))
    assert local['account_id'] == result['account_id']
    assert call('GET', 'user/profile', token=local['token'])['password_set']
    withdrawal = dict(asset='USDT', chain='fixture', to_address='test-only', amount='1')
    session = call('POST', 'auth/login', dict(email=email, password=new))['token']
    def rejected():
        response = call('POST', 'withdrawals', withdrawal, session, 400)
        assert response['error'] == 'withdrawals temporarily disabled'
        assert sql(f"SELECT frozen_atoms FROM accounts WHERE user_id={uid} AND asset='USDT'") == '0'
        assert sql(f"SELECT count(*) FROM withdrawals WHERE user_id={uid}") == '0'
    rejected()
    sql(f"UPDATE users SET withdrawal_blocked_until=now(),self_frozen=true WHERE id={uid}")
    # Account status may also block the gateway before forwarding to OMS.
    call('POST', 'auth/refresh', {}, session, 401)
    sql(f"UPDATE users SET self_frozen=false WHERE id={uid}")
    from catalog_fixture import wait
    def gateway_ready():
        try:
            call('GET', 'orders', token=session)
            return True
        except AssertionError as err:
            if err.args[0] != ('GET', 'orders', 401, 200):
                raise
            return False
    wait(gateway_ready)
    assert call('POST', 'withdrawals', withdrawal, session)['status'] == 'pending'
    print('Withdrawal cooldown and expiry passed', flush=True)
    from second_factor import verify_factors
    verify_factors(call, sql, messages, credential, address, new, local)
    from security_settings import verify_settings
    verify_settings(call, sql, messages, email, new, uid, port)
    assert messages.empty()
    print('Email verification, cooldown, lockout, expiry, password reset and invalidation passed', flush=True)
    return credential, mfa_user
