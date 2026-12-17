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

    sql(f"INSERT INTO account_sessions(sid,user_id,device_id,summary,source,security_version,expires_at) SELECT 'old-fixture',id,'old','old','',security_version,now()-interval '90 days' FROM users WHERE id={uid}")
    api('retention/run',{},403,key=token)
    assert api('retention/run',{})['account_sessions'] >= 1
    assert sql("SELECT count(*) FROM account_sessions WHERE sid='old-fixture'") == '0'
    call('GET','user/profile',token=token)
    route=f'users/{uid}/mail'
    api(route,expected=403,key=token)
    notice=sql(f"""INSERT INTO account_notices(user_id,address,kind,phrase,attempts,next_attempt,retryable)
            VALUES({uid},'test@test.invalid','password_changed','hidden-footer',1,now()+interval '1 minute',true) RETURNING id""").splitlines()[0]
    queue=api(route)['pending']
    assert any(row['id']==notice for row in queue)
    assert 'hidden-footer' not in str(queue) and '@' not in str(queue)
    api(f'mail/{notice}/retry',{})
    api(f'mail/{notice}/retry',{},409)
    api('maintenance',dict(paused=True),403,key=token)
    assert api('maintenance',dict(paused=True))['paused']
    try:
        assert api('maintenance')['in_flight']==0
        assert api('maintenance',dict(instance_id='test-account',mode='MAINTENANCE'))['mode']=='MAINTENANCE'
        assert sql("SELECT mode FROM account_service_controls WHERE instance_id='test-account'")=='MAINTENANCE'
        api('maintenance',dict(instance_id='other',mode='RUNNING'),409)
        call('GET','user/profile',token=token,alternate=True)
        err=call('POST','auth/register',dict(email='paused@test.invalid',password='Blue-Local-123'),expected=503,alternate=True)
        assert err['code']=='account_maintenance'
        api('retention/run',{},503)
        assert sql("SELECT count(*) FROM users WHERE email='paused@test.invalid'")=='0'
    finally:
        assert not api('maintenance',dict(paused=False))['paused']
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
    route=f'accounts/{child}/tier'
    tier=api(route)
    assert tier['configured'] and tier['computed_tier']==2
    assert api(route+'/pin',dict(tier=7,reason='test tier'),op='pin')['tier']==7
    assert api(f'accounts/{uid}/tier')['effective_tier']==7
    api(route+'/unpin',dict(reason='test unpin'),op='unpin')
    assert api(route)['effective_tier']==2
    api(route+'/pin',dict(tier=16,reason='invalid'),expected=400,op='bad')
    from catalog_fixture import wait
    from check_ws_login_after_account_register import transfer_to_trading
    seller=call('POST','auth/register',dict(email='counterparty@test.invalid',password='Counterparty-219!'),expected=201)['token']
    transfer_to_trading(base,seller,100000000000)
    call('POST','orders',dict(symbol='BTC_USDT',side='sell',margin_mode='cross', order_type='gtc',price='100',quantity='4'),seller)
    wait(lambda: sql("SELECT count(*) FROM fills")=='8')
    wait(lambda: sql(f'SELECT count(distinct user_id) FROM fills WHERE user_id IN ({uid},{int(child)})')=='2')
    assert api(route)['effective_tier']==3
    assert api(f'accounts/{uid}/tier')['notional_atoms']=='30000000000'
    print('Owner tier, child pin, unpin and combined traded volume passed',flush=True)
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
    commission=api('commission-balances')
    assert commission['balance_atoms'] is None and commission['source']=='fills'
    assert commission['recorded_net_fees_atoms']==sql('SELECT sum(fee_atoms) FROM fills')
    ledger=api('insurance-ledger')['items']
    assert ledger[-1]['kind']=='opening' and ledger[-1]['balance_atoms']=='0'
    before=int(ledger[0]['balance_atoms'])
    assert before==int(sql('SELECT balance_atoms FROM insurance_fund WHERE id=1'))
    print('After fills, insurance balance and net fees',before,commission['recorded_net_fees_atoms'],flush=True)
    sql('BEGIN; UPDATE insurance_fund SET balance_atoms=-100 WHERE id=1; ROLLBACK')
    assert api('insurance-ledger')['items']==ledger
    sql('UPDATE insurance_fund SET balance_atoms=-123 WHERE id=1')
    after=api('insurance-ledger')['items'][0]
    assert after['kind']=='batch' and after['balance_atoms']=='-123'
    assert int(after['delta_atoms'])==-123-before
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
    from public_keys import key_authenticator
    next_code = key_authenticator(call, sql, main, principal['password'], owner)
    call('POST','api-keys',dict(public_key=base64.b64encode(secrets.token_bytes(32)).decode(),
         scope=['read'],password=principal['password'],totp=next_code()),selected,operation='compliance')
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

def verify_coins(call,sql,uid,token,signed):
    from concurrent.futures import ThreadPoolExecutor
    def balance():
        return int(sql(f"SELECT balance_atoms FROM accounts WHERE user_id={uid} AND asset='USDT'"))
    def request(auth):
        return call('POST','test-coins',{},auth,operation='same-claim',alternate=auth!=token)
    before=balance()
    with ThreadPoolExecutor(2) as workers:
        x,y=list(workers.map(request,[signed,token]))
    assert x==y and x['status']=='applied' and x['amount']=='10.00000000'
    assert balance()==before+10*10**8
    assert call('GET','test-coins',token=signed)['requests']==[x]
    cooldown=call('POST','test-coins',{},token,429,operation='other-claim')
    assert cooldown['retry_after_ms']>0 and cooldown['next_allowed_at']
    assert request(signed)==x and balance()==before+10*10**8
    print('Test coins, cross-gateway idempotency, shared cooldown and amount passed',flush=True)
