"""End-to-end trading identity isolation with a single funding wallet."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json

from catalog_fixture import wait
from check_ws_login_after_account_register import Ws


def verify(call, sql, uid, token, other, port, order):
    accounts = call('GET', 'subaccounts', token=token)['accounts']
    assert len(accounts) == 2 and accounts[0]['account_id'] == str(uid) and accounts[0]['is_main']
    child = call('POST', 'subaccounts', dict(label='Hedge'), token, operation='create-child')
    assert child == call('POST', 'subaccounts', dict(label='Hedge'), token, operation='create-child')
    call('POST', 'subaccounts', dict(label='Different'), token, 409, operation='create-child')
    assert not child['is_main'] and child['label'] == 'Hedge'
    cid = int(child['account_id'])
    select = dict(account_id=str(cid))
    call('POST', 'auth/refresh', select, other, 404)
    signed = call('POST', 'auth/refresh', select, token)['token']
    assert call('POST', 'auth/refresh', {}, signed)['account_id'] == str(cid)
    assert call('GET', 'user/profile', token=signed)['id'] == uid
    call('POST', 'withdrawals', {}, signed, 403)
    assert sql(f'SELECT count(*) FROM accounts WHERE user_id={cid}') == '0'

    def balance():
        return int(sql(f"SELECT balance_atoms FROM accounts WHERE user_id={uid} AND asset='USDT'"))

    def move(auth, amount, ref, direction='to_trading'):
        return call('POST', 'transfers', dict(direction=direction, amount=amount, client_transfer_id=ref), auth)

    before = balance()
    with ThreadPoolExecutor(2) as pool:
        results = list(pool.map(lambda t: move(t, '6000', 'race'), [token, signed]))
    assert sum(r['status'] == 'rejected' for r in results) == 1
    wait(lambda: balance() == before - 6000 * 10**8)
    assert move(signed, '1000', 'in')['status'] in ('pending', 'done')
    wait(lambda: sql(f"SELECT status FROM transfers WHERE user_id={cid} AND client_transfer_id='in'") == '2')
    deposited = balance()
    move(signed, '1000', 'in')
    assert balance() == deposited == before - 7000 * 10**8
    main_ws, child_ws = Ws('127.0.0.1', port), Ws('127.0.0.1', port)
    with closing(main_ws.sock), closing(child_ws.sock):
        for conn, auth in [(main_ws, token), (child_ws, signed)]:
            conn.send_text(json.dumps(dict(type='auth', token=auth)))
            assert conn.wait_for({1, 2})[0] == 1
        assert move(signed, '1', 'out', 'to_funding')['status'] in ('pending', 'done')
        import struct
        for conn in [main_ws, child_ws]:
            while True:
                value = struct.unpack_from('<d', conn.wait_for({8}), 9)[0]
                if round(value * 10**8) == deposited + 10**8:
                    break
    wait(lambda: balance() == deposited + 10**8)
    assert sql(f"SELECT count(*) FROM accounts WHERE user_id={cid}") == '0'
    assert sql(f"SELECT count(*) FROM fund_audit WHERE user_id={uid} AND ref_id IN (SELECT id FROM transfers WHERE user_id={cid} AND client_transfer_id IN ('in','out')) AND kind IN ('transfer_out_w','transfer_in_w')") == '2'
    ws = Ws('127.0.0.1', port)
    with closing(ws.sock):
        ws.send_text(json.dumps(dict(type='auth', token=signed)))
        assert ws.wait_for({1, 2})[0] == 1
        oid = call('POST', 'orders', dict(order, client_order_id='hedge-test'), signed)['order_id']
        assert ws.wait_for({6, 13})[0] == 6
        wait(lambda: sql(f"SELECT user_id FROM orders WHERE id={int(oid)}") == str(cid))
    assert 'hedge-test' not in json.dumps(call('GET', 'orders', token=token))
    assert 'hedge-test' in json.dumps(call('GET', 'orders', token=signed))
    assert call('POST', 'auth/refresh', dict(account_id=str(uid)), signed)['account_id'] == str(uid)
    print('Subaccount isolation, WS, wallet race, replay, return and audit passed', flush=True)
    return signed
