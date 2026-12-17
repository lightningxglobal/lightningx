"""Enable Gmail for account-service using a trusted local ops.py launcher."""
from email.utils import parseaddr
import getpass
import json
import os
from pathlib import Path
import runpy
import smtplib
import ssl
import sys
import urllib.request
import warnings


def required_path(name):
    path = Path(os.environ.pop(name, ''))
    if not path.is_absolute() or not path.is_file():
        sys.exit(f'Set {name} to an existing absolute file path.')
    return path


def check_health():
    with urllib.request.urlopen('http://127.0.0.1:4030/health', timeout=4) as result:
        if result.status != 200:
            raise RuntimeError('Account service health check failed.')


def main():
    if len(sys.argv) != 1 or not sys.stdin.isatty():
        sys.exit('Run directly in Terminal with no arguments.')
    config = required_path('ACCOUNT_MAIL_CONFIG')
    launcher = required_path('ACCOUNT_OPS_PATH')
    mail = json.loads(config.read_text())['mail']
    expected = dict(host='smtp.gmail.com', port=587, security='starttls',
                    provider='smtp', password_env='ACCOUNT_SMTP_PASSWORD')
    username = mail['username']
    if (any(mail.get(k) != v for k, v in expected.items()) or not username
            or parseaddr(mail['from'])[1] != username):
        sys.exit('Check the Gmail settings in ACCOUNT_MAIL_CONFIG.')
    print('Gmail sender:', username)
    with warnings.catch_warnings():
        warnings.simplefilter('error', getpass.GetPassWarning)
        password = getpass.getpass('Google app password (hidden): ').replace(' ', '')
    if len(password) != 16 or not password.isascii() or not password.isalnum():
        sys.exit('Expected a 16-character Google app password. Nothing changed.')
    try:
        with smtplib.SMTP('smtp.gmail.com', 587, timeout=10) as smtp:
            smtp.starttls(context=ssl.create_default_context())
            smtp.login(username, password)
    except (OSError, smtplib.SMTPException):
        sys.exit('Gmail connection or login failed. Nothing changed.')

    print('Gmail login OK. Enabling delivery can send queued security notices from the last hour.')
    print('Rollback uses launcher settings. A password held only by the old process cannot be restored.')
    if input('Type YES to enable real delivery and restart account-service: ') != 'YES':
        sys.exit('Nothing changed.')

    ops = runpy.run_path(str(launcher))
    act, env = ops['act'], ops['env']
    previous = env.copy()
    act('account-service', 'stop')
    env.update(ACCOUNT_MAIL_CONFIG=str(config), ACCOUNT_SMTP_PASSWORD=password)
    try:
        act('account-service', 'start')
        check_health()
    except Exception:
        env.clear()
        env.update(previous)
        act('account-service', 'stop')
        act('account-service', 'start')
        check_health()
        sys.exit('Could not start with Gmail. Restarted with launcher settings.')
    print('Gmail enabled for this account-service process. Return to Verify email and click Send code.')


if __name__ == '__main__':
    main()
