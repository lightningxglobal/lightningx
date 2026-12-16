"""Exercise real MFA flows with an independent TOTP calculation."""
import base64
import hmac
import time


def pin(seed):
    step = int(time.time()) // 30
    digest = hmac.digest(base64.b32decode(seed), step.to_bytes(8, 'big'), 'sha1')
    index = digest[-1] & 15
    value = int.from_bytes(digest[index:index+4], 'big') & 0x7fffffff
    return f'{value % 1000000:06}'


def verify_factors(call, sql, messages, credential, address, password, local):
    token = local['token']
    uid = local['account_id']
    login = dict(email=address, password=password)
    mfa = 'auth/login/mfa'

    def mail():
        dest, code = messages.get(timeout=5)
        assert dest == address and len(code) == 6
        return code

    def send(purpose):
        call('POST', 'auth/email/otp/send', dict(action=purpose), token)
        return mail()

    first = call('POST', 'auth/login', login, device='unseen')
    assert first['factor'] == 'email' and 'token' not in first
    proof = dict(ticket=first['ticket'], code=mail())
    call('POST', mfa, proof, expected=401)
    assert call('POST', mfa, proof, device='unseen')['account_id'] == uid
    call('POST', mfa, proof, device='unseen', expected=401)
    assert call('POST', 'auth/login', login, device='unseen')['account_id'] == uid
    proof = dict(password=password)
    call('POST', 'auth/totp/enroll', dict(password='wrong'), token, 401)
    assert sql(f"SELECT failed_logins FROM users WHERE id={uid}") == '1'
    sql(f"UPDATE users SET locked_until=now()+interval '1 minute' WHERE id={uid}")
    call('POST', 'auth/totp/enroll', proof, token, 401)
    sql(f"UPDATE users SET locked_until=NULL WHERE id={uid}")
    call('POST', 'auth/totp/enroll', proof, token)
    call('DELETE', 'auth/totp/pending', {}, token, 204)
    enrollment = call('POST', 'auth/totp/enroll', proof, token)
    assert enrollment['seed'] in enrollment['uri']
    otp = send('totp_confirm')
    code = pin(enrollment['seed'])
    enabled = call('POST', 'auth/totp/confirm', dict(proof, email_code=otp, code=code), token)
    codes = enabled['recovery_codes']
    assert len(set(codes)) == 10
    ticket = call('POST', 'auth/google', credential())
    assert ticket['factor'] == 'totp' and 'token' not in ticket
    call('POST', mfa, dict(ticket=ticket['ticket'], code=code), expected=401)
    call('POST', mfa, dict(ticket=ticket['ticket'], code=codes[0]))
    login_ticket = call('POST', 'auth/login', login)['ticket']
    call('POST', mfa, dict(ticket=login_ticket, code=codes[0]), expected=401)
    assert call('GET', 'auth/recovery-codes', token=token)['remaining'] == 9
    sql("UPDATE account_email_sends SET sent_at=now()-interval '61 seconds' WHERE purpose='login'")
    two = call('POST', 'auth/google', credential(), device='new-browser')
    assert two['factor'] == 'totp_email' and 'token' not in two
    proof2 = dict(ticket=two['ticket'], code=codes[1])
    call('POST', mfa, proof2, expected=401, device='new-browser')
    assert call('POST', mfa, dict(proof2, email_code=mail()), device='new-browser')['account_id'] == uid
    # Exercise a fresh step without sleeping for a wall clock boundary.
    sql(f"UPDATE account_totp SET last_step=-1 WHERE user_id={uid}")
    regenerated = call('POST', 'auth/recovery-codes/regenerate',
                       dict(proof, code=pin(enrollment['seed'])), token)['recovery_codes']
    assert len(regenerated) == 10 and set(codes).isdisjoint(regenerated)
    for _ in range(5):
        call('POST', mfa, dict(ticket=login_ticket, code=codes[2]), expected=401)
    call('POST', mfa, dict(ticket=login_ticket, code=regenerated[0]), expected=401)
    assert sql(f"SELECT locked_until>now() FROM account_totp WHERE user_id={uid}") == 't'
    sql(f"UPDATE account_totp SET locked_until=now(),failure_since=NULL WHERE user_id={uid}")
    sql("UPDATE account_email_sends SET sent_at=now()-interval '61 seconds' WHERE purpose='reset'")
    call('POST', 'auth/password/reset/request', dict(email=address))
    dest, secret = messages.get(timeout=5)
    assert dest == address
    reset = dict(token=secret, new_password=password)
    sql(f"UPDATE account_email_codes SET version=version-1 WHERE user_id={uid} AND purpose='reset'")
    call('POST', 'auth/password/reset/confirm', dict(reset, code='00000'), expected=400)
    sql(f"UPDATE account_email_codes SET version=version+1 WHERE user_id={uid} AND purpose='reset'")
    call('POST', 'auth/password/reset/confirm', reset, expected=401)
    assert sql(f"SELECT failures FROM account_totp WHERE user_id={uid}") == '5'
    call('POST', 'auth/password/reset/confirm', dict(reset, code=regenerated[0]))
    call('POST', mfa, dict(ticket=login_ticket, code=regenerated[1]), expected=401)
    ticket = call('POST', 'auth/login', login)['ticket']
    token = call('POST', mfa, dict(ticket=ticket, code=regenerated[1]))['token']
    call('POST', 'auth/totp/disable', dict(proof, code=regenerated[2]), token, 400)
    otp = send('totp_disable')
    call('POST', 'auth/totp/disable', dict(proof, code=regenerated[2], email_code=otp), token)
    assert not call('GET', 'user/profile', token=token)['totp_enabled']
    assert call('POST', 'auth/login', login)['account_id'] == uid
    print('New devices, Gmail and password MFA, lockout, recovery, reset and disable passed', flush=True)
