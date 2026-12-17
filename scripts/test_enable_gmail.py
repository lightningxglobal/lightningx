import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name('enable-gmail.py')


class EnableGmailTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.config = Path(tmp.name) / 'mail.json'
        self.config.write_bytes((SCRIPT.parents[1] / 'services/account/mail.example.json').read_bytes())
        self.ops = Path(tmp.name) / 'ops.py'
        self.ops.touch()
        self.env = {'ACCOUNT_MAIL_CONFIG': 'previous'}
        self.calls = []

    def run_script(self, answer='YES', fail=False):
        def act(name, mode):
            self.calls.append((name, mode, self.env.copy()))
            if fail and len(self.calls) == 2:
                raise RuntimeError()

        with patch.dict(os.environ, ACCOUNT_MAIL_CONFIG=str(self.config), ACCOUNT_OPS_PATH=str(self.ops)), \
             patch('sys.argv', [str(SCRIPT)]), patch('sys.stdin.isatty', return_value=True), \
             patch('getpass.getpass', return_value='abcd efgh ijkl mnop'), \
             patch('builtins.input', return_value=answer), patch('builtins.print'), \
             patch('smtplib.SMTP') as smtp, patch('urllib.request.urlopen') as health, \
             patch('runpy.run_path', return_value={'env': self.env, 'act': act}):
            health.return_value.__enter__.return_value.status = 200
            self.smtp = smtp
            exec(compile(SCRIPT.read_bytes(), str(SCRIPT), 'exec'), {'__name__': '__main__'})

    def test_only_account_receives_password(self):
        self.run_script()
        client = self.smtp.return_value.__enter__.return_value
        client.starttls.assert_called_once()
        client.login.assert_called_once_with('yourname@gmail.com', 'abcdefghijklmnop')
        self.assertEqual([(n, m) for n, m, _ in self.calls],
                         [('account-service', 'stop'), ('account-service', 'start')])
        self.assertNotIn('ACCOUNT_SMTP_PASSWORD', self.calls[0][2])
        self.assertEqual(self.calls[1][2]['ACCOUNT_MAIL_CONFIG'], str(self.config))
        self.assertEqual(self.calls[1][2]['ACCOUNT_SMTP_PASSWORD'], 'abcdefghijklmnop')

    def test_cancel_keeps_service_running(self):
        with self.assertRaises(SystemExit):
            self.run_script(answer='no')
        self.assertEqual(self.calls, [])

    def test_reject_other_hosts_before_login(self):
        data = json.loads(self.config.read_text())
        data['mail']['host'] = 'other.invalid'
        self.config.write_text(json.dumps(data))
        with self.assertRaises(SystemExit):
            self.run_script()
        self.smtp.assert_not_called()
        self.assertEqual(self.calls, [])

    def test_failure_restores_launcher_settings(self):
        with self.assertRaises(SystemExit):
            self.run_script(fail=True)
        self.assertEqual(self.calls[-1], ('account-service', 'start', {'ACCOUNT_MAIL_CONFIG': 'previous'}))
