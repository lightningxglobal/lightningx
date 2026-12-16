"""Control-plane checks on a disposable isolated stack only."""
import json
from urllib.error import HTTPError
from urllib.request import Request
from catalog_fixture import http


def verify(base, secret, token, uid, sql, call, port):
    def api(path, data=None, expected=200, key=secret, op='test'):
        req = Request(base + '/internal/v1/account/' + path,
                      headers={**({'Authorization':'Bearer '+key} if key else {}),'Content-Type':'application/json','Idempotency-Key':op},
                      data=json.dumps(data).encode() if data is not None else None)
        try:
            res=http.open(req, timeout=10)
        except HTTPError as exc:
            res=exc
        with res:
            assert res.status==expected,(path,res.status,expected)
            return json.loads(res.read()) if expected==200 else None

    user=f'users/{uid}/'
    api(user+'status',key=token,expected=403)
    api(user+'status',key=None,expected=403)
    api('fund-requests?kind=deposit&pending=true',expected=503)
    assert api('fund-requests?kind=withdrawal&limit=1&before=1')['items']==[]
    assert api('fund-requests?kind=deposit&limit=1&before=1')['items']==[]
    api(user+'delete', expected=404)
    assert not api(user+'status')['frozen']
    child=api(user+'accounts')['accounts'][1]['account_id']
    assert api('accounts/'+child)['owner_id']==str(uid)
    req=dict(level=3,reason='approved by test')
    result=api(user+'kyc',req,op='review')
    assert result==api(user+'kyc',req,op='review')
    api(user+'kyc',dict(req,level=4),409,op='review')
    assert api(user+'status')['kyc_level']==3
    fund=dict(kind='insurance_fund',purpose='test',label='insurance',risk_group=1,reason='test')
    fund_id=api('system-accounts',fund,op='insurance')['account_id']
    assert api('system-accounts',fund,op='insurance')['account_id']==fund_id
    assert any(x['account_id']==fund_id for x in api('system-accounts')['accounts'])
    assert api('accounts/'+fund_id)['kind']=='insurance_fund'
    assert api('fund-requests?kind=transfer&limit=1')['items']
    assert api('commission-balances')['balance_atoms'] is None
    sql('BEGIN; UPDATE insurance_fund SET balance_atoms=-100 WHERE id=1; ROLLBACK')
    assert api('insurance-ledger')['items'][0]['balance_atoms']=='0'
    sql('UPDATE insurance_fund SET balance_atoms=-123 WHERE id=1')
    assert api('insurance-ledger')['items'][0]['delta_atoms']=='-123'
    print('Private administration, KYC, ownership, funds, opening and rollback passed', flush=True)

    from contextlib import closing
    from check_ws_login_after_account_register import Ws
    principal=dict(email='compliance@test.invalid', password='Compliance-Test-219!')
    new=call('POST','auth/register',principal,expected=201)
    main=new['token']
    owner=int(new['user']['id'])
    path=f'users/{owner}/freeze'
    child=call('POST','subaccounts',{},main,operation='child')['account_id']
    selected=call('POST','auth/refresh',dict(account_id=child),main)['token']
    call('POST','auth/refresh',dict(account_id=fund_id),main,404)
    import base64, secrets
    call('POST','api-keys',dict(public_key=base64.b64encode(secrets.token_bytes(32)).decode(),
         scope=['read'],password=principal['password']),selected,operation='compliance')
    first, second = Ws('127.0.0.1', port), Ws('127.0.0.1', port)
    with closing(first.sock), closing(second.sock):
        for ws,auth in [(first,main),(second,selected)]:
            ws.send_text(json.dumps(dict(type='auth',token=auth)))
            assert ws.wait_for({1,2})[0]==1
        assert api(path,dict(frozen=True,reason='test'),op='lock')['frozen']
        for ws in [first,second]:
            ws.sock.settimeout(5)
            assert ws.sock.recv(1)==b''
    for auth in [main,selected]:
        call('POST','auth/refresh',{},auth,401)
    assert sql(f'SELECT count(*) FROM account_public_keys WHERE user_id={owner} AND revoked_at IS NULL')=='0'
    sql(f'UPDATE users SET self_frozen=true WHERE id={owner}')
    assert api(path,dict(frozen=False,reason='test'),op='unlock')['frozen']
    print('Admin freeze terminates parent and child sessions and preserves self-freeze',flush=True)
