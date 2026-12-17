"""Operator controls on disposable accounts, with two private gateways."""
import json
from urllib.error import HTTPError
from urllib.request import Request

from catalog_fixture import http, wait


def verify(base, key, call, sql, uid, token, maker, order, restart):
    def admin(path='account-control', expected=200, bearer=key, **body):
        req = Request(base + '/internal/v1/admin/' + path,
                      headers={'Authorization': 'Bearer ' + bearer, 'Content-Type': 'application/json'},
                      data=json.dumps(dict(user_id=uid, **body)).encode())
        try:
            res = http.open(req, timeout=5)
        except HTTPError as exc:
            res = exc
        with res:
            assert res.status == expected, (path, res.status, expected)
            return json.load(res) if expected == 200 else None

    def action(path, ref, **body):
        admin(path, request_id=ref, **body)
        wait(lambda: admin(request_id=ref)['status'] not in ('draining', 'submitting'))
        result = admin(request_id=ref)
        assert admin(path, request_id=ref, **body) == result
        return result

    admin(expected=403, bearer=token)
    call('POST', 'admin/account-control', dict(user_id=uid), token, expected=404)
    policy = dict(close_only=False, block_outflow=True, max_leverage=1)
    assert admin(policy=policy)['max_leverage'] == 1
    assert call('POST', 'orders', order, token, 400, alternate=True)['reason'] == 'account_restricted'
    transfer = dict(direction='to_funding', amount='1', client_transfer_id='blocked')
    call('POST', 'transfers', transfer, token, 403)
    error = call('POST', 'withdrawals', dict(asset='USDT', chain='TEST', to_address='test', amount='1'), token, 400)
    assert error['error'] == 'account outflow blocked', error
    assert sql(f"SELECT count(*) FROM transfers WHERE user_id={uid} AND client_transfer_id='blocked'") == '0'
    admin(policy=dict(close_only=False, block_outflow=False, max_leverage=None))
    oid = int(call('POST', 'orders', dict(order, price='99'), token)['order_id'])
    trigger = dict(order, order_type='limit', trigger_price='120', trigger_when='rising')
    tid = int(call('POST', 'trigger-orders', trigger, token)['order_id'])
    assert admin(policy=dict(policy, close_only=True, max_leverage=None))['close_only']
    assert call('POST', 'orders', order, token, 400)['reason'] == 'account_restricted'
    assert call('POST', 'trigger-orders', trigger, token, 400)['reason'] == 'account_restricted'
    assert action('cancel-all', 'cancel-1')['status'] == 'completed'
    wait(lambda: sql(f"SELECT count(*) FROM orders WHERE id IN ({oid},{tid}) AND status=5") == '2')
    # The earlier admin tier test left a long position here. Supply only a fraction.
    call('POST', 'orders', dict(order, quantity='0.1'), maker)
    result = action('force-close', 'partial-1', symbol='BTC_USDT', margin_mode='cross')
    assert result['status'] == 'partial', result
    assert 0 < result['remaining_lots'] < result['requested_lots']
    assert result['margin_mode'] == 'cross'
    admin('force-close', 409, request_id='partial-1', symbol='BTC_USDT', margin_mode='isolated')
    admin('cancel-all', 409, request_id='partial-1')
    call('POST', 'orders', dict(order, quantity='4'), maker)
    result = action('force-close', 'close-2', symbol='BTC_USDT', margin_mode='cross')
    assert result['status'] == 'completed' and result['remaining_lots'] == 0, result
    assert action('force-close', 'flat-3', symbol='BTC_USDT', margin_mode='cross')['status'] == 'flat'
    admin(policy=dict(close_only=False, block_outflow=False, max_leverage=None))
    # Simulate interruption between a terminal fill and the action status write.
    admin(policy=policy)
    sql(f"INSERT INTO oms_admin_actions(user_id,request_id,status,symbol,margin_mode,order_id) VALUES "
        f"({uid},'recover','submitting','BTC_USDT','cross',{int(result['order_id'])})")
    restart()
    wait(lambda: sql(f"SELECT status FROM oms_admin_actions WHERE user_id={uid} AND request_id='recover'") == 'unknown')
    assert admin(request_id='recover')['status'] == 'unknown'
    assert admin('force-close', request_id='recover', symbol='BTC_USDT', margin_mode='cross')['status'] == 'unknown'
    assert admin(request_id='recover', reconciled=True)['status'] == 'reconciled'
    assert call('POST', 'orders', order, token, 400)['reason'] == 'account_restricted'
    admin(policy=dict(close_only=False, block_outflow=False, max_leverage=None))
    print('OMS controls, two gateways, outflow, cancel, partial and full operator close passed', flush=True)
