// 组件样例页（只在开发环境可见，地址 /dev/components）：每个基础件的各种状态，加四个版式模板。
// 顶上的开关切主题、涨跌配色、语言——两套主题、两种语言都在这一页走查；视觉回归（e2e/visual.spec.ts）截的也是它。
// 样例里的说明文字是给开发者看的，写死英文；基础件自带的文字（重试、关闭…）走文案键，会跟着语言变。
import { useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { ApiError } from '../../api/client'
import { useAsyncAction } from '../../shared/hooks/useAsyncAction'
import { usePageTitle } from '../../shared/hooks/usePageTitle'
import { setLanguage, useLanguage } from '../../shared/i18n'
import { LANGUAGES, THEMES, UP_DOWN, type Language, type Theme, type UpDown } from '../../shared/prefs/prefs'
import { setTheme, setUpDown, useTheme, useUpDown } from '../../shared/theme/theme'
import {
  Button, Checkbox, ConfirmDialog, DataTable, DataTablePage, Dialog, EmptyState, ErrorNotice, ErrorState, FormPage, FormSection, IconButton, LocalTime, Menu, Notice, Num,
  NumberInput, Pagination, Panel, Select, Skeleton, StaleState, Tabs, Tag, TextInput, Tooltip, UnavailableState, useToast,
  type ButtonVariant, type Column, type DataState, type ToastKind,
} from '../../shared/ui'
import './samples.css'

function Section({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <section className="sample-section" data-testid={`sample-${id}`}>
      <h2>{title}</h2>
      <div className="sample-body">{children}</div>
    </section>
  )
}

const Row = ({ children }: { children: ReactNode }) => <div className="sample-row">{children}</div>

const SWATCHES = ['--bg-0', '--bg-1', '--bg-2', '--bg-3', '--line', '--line-strong', '--up', '--down', '--buy', '--sell', '--accent', '--warn', '--danger'] as const
const TEXTS = ['--text-1', '--text-2', '--text-3', '--up', '--down', '--accent', '--warn', '--danger'] as const
const SIZES = [['--fs-data', '--lh-data'], ['--fs-sm', '--lh-body'], ['--fs-body', '--lh-body'], ['--fs-lg', '--lh-lg'], ['--fs-xl', '--lh-xl'], ['--fs-2xl', '--lh-2xl']] as const
const VARIANTS: ButtonVariant[] = ['default', 'primary', 'buy', 'sell', 'danger', 'ghost']
const TOASTS: ToastKind[] = ['info', 'success', 'fill', 'cancel', 'reject', 'error']

interface SampleRow { id: string; time: string; symbol: string; side: 'Buy' | 'Sell'; price: string; qty: string; pnl: string; status: string }
const ROWS: SampleRow[] = [
  { id: '1001', time: '14:02:11', symbol: 'BTC/USDT', side: 'Buy', price: '65,124.50', qty: '0.200', pnl: '12.40', status: 'Filled' },
  { id: '1002', time: '14:03:40', symbol: 'ETH/USDT', side: 'Sell', price: '3,299.00', qty: '1.500', pnl: '-3.15', status: 'Open' },
  { id: '1003', time: '14:07:02', symbol: 'BTC/USDT', side: 'Sell', price: '65,900.00', qty: '0.300', pnl: '0.00', status: 'Cancelled' },
]
const COLUMNS: Column<SampleRow>[] = [
  { key: 'id', header: 'Order ID', numeric: true, align: 'left', render: (r) => r.id },
  { key: 'time', header: 'Time', render: (r) => <span className="num">{r.time}</span> },
  { key: 'symbol', header: 'Contract', render: (r) => r.symbol },
  { key: 'side', header: 'Side', render: (r) => <span className={r.side === 'Buy' ? 'buy-t' : 'sell-t'}>{r.side}</span> },
  { key: 'price', header: 'Price', numeric: true, render: (r) => r.price },
  { key: 'qty', header: 'Quantity', numeric: true, render: (r) => r.qty },
  { key: 'pnl', header: 'PnL (USDT)', numeric: true, render: (r) => <Num value={r.pnl} signed /> },
  { key: 'status', header: 'Status', render: (r) => <Tag tone={r.status === 'Filled' ? 'ok' : r.status === 'Open' ? 'accent' : 'neutral'}>{r.status}</Tag> },
]

// 一个带信封的失败：提示条显示本站按错误码给的文案，服务端原文只在「详情」里
const SAMPLE_ERROR = new ApiError(503, { errCode: 9003, errMsg: '读投影不可用', retry: 'RETRY_BACKOFF', retryAfterMs: 500n, requestId: 'req-7f3a' }, '9003')

const PANEL_STATES: { name: string; state: DataState }[] = [
  { name: 'Loading', state: { kind: 'loading' } },
  { name: 'Empty', state: { kind: 'empty' } },
  { name: 'Error', state: { kind: 'error', onRetry: () => undefined } },
  { name: 'Stale', state: { kind: 'stale' } },
  { name: 'Not enabled', state: { kind: 'unavailable' } },
]

function Toolbar() {
  const theme = useTheme()
  const upDown = useUpDown()
  const language = useLanguage()
  const { t } = useTranslation()
  return (
    <div className="sample-toolbar">
      <Tabs<Theme> variant="segment" label={t('settings.theme')} value={theme} onChange={setTheme} items={THEMES.map((v) => ({ value: v, label: t(v === 'dark' ? 'settings.themeDark' : 'settings.themeLight') }))} />
      <Tabs<UpDown> variant="segment" label={t('settings.upDown')} value={upDown} onChange={setUpDown} items={UP_DOWN.map((v) => ({ value: v, label: t(v === 'green-up' ? 'settings.greenUp' : 'settings.redUp') }))} />
      <Tabs<Language> variant="segment" label={t('settings.language')} value={language} onChange={(l) => void setLanguage(l)} items={LANGUAGES.map((l) => ({ value: l, label: t(`lang.${l}`) }))} />
    </div>
  )
}

function Buttons() {
  const [run, pending] = useAsyncAction(() => new Promise<void>((resolve) => setTimeout(resolve, 1500)))
  return (
    <>
      {(['sm', 'md', 'lg'] as const).map((size) => (
        <Row key={size}>{VARIANTS.map((v) => <Button key={v} variant={v} size={size}>{v}</Button>)}</Row>
      ))}
      <Row>
        <Button disabled>disabled</Button>
        <Button variant="primary" loading>loading</Button>
        <Button variant="buy" loading={pending} onClick={() => void run()}>Buy / Long 0.5 BTC</Button>
        <IconButton icon="sliders" label="Settings" />
        <IconButton icon="x" label="Close" size="sm" />
      </Row>
      <Row><Button variant="buy" size="lg" wide>Buy / Long 0.5 BTC</Button><Button variant="sell" size="lg" wide>Sell / Short 0.5 BTC</Button></Row>
    </>
  )
}

function Inputs() {
  const [text, setText] = useState('alpha')
  const [price, setPrice] = useState('65124.50')
  const [qty, setQty] = useState('')
  const [tif, setTif] = useState('gtc')
  const [reduceOnly, setReduceOnly] = useState(false)
  return (
    <div className="sample-grid">
      <TextInput label="Username" value={text} onChange={(e) => setText(e.target.value)} hint="3–32 letters, digits or underscores" />
      <TextInput label="Email" value="not-an-email" readOnly error="That email address is not valid" />
      <TextInput label="Disabled" value="read only" disabled readOnly />
      <NumberInput label="Price" value={price} onChange={setPrice} scale={2} step={50n} suffix="USDT" hint="Tick size 0.50" />
      <NumberInput label="Quantity" value={qty} onChange={setQty} scale={3} step={1n} suffix="BTC" placeholder="0.001" error={qty === '' ? 'Enter a quantity' : undefined} />
      <Select label="Time in force" value={tif} onChange={setTif} options={[{ value: 'gtc', label: 'Good till cancelled (GTC)' }, { value: 'ioc', label: 'Immediate or cancel (IOC)' }, { value: 'fok', label: 'Fill or kill (FOK)' }, { value: 'post', label: 'Post only', disabled: true }]} />
      <Checkbox label="Reduce only" checked={reduceOnly} onChange={setReduceOnly} />
    </div>
  )
}

function Overlays() {
  const { t } = useTranslation()
  const toast = useToast()
  const [dialog, setDialog] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const [danger, setDanger] = useState(false)
  return (
    <>
      <Row>
        <Button onClick={() => setDialog(true)}>Dialog</Button>
        <Button onClick={() => setConfirm(true)}>Confirm dialog</Button>
        <Button variant="danger" onClick={() => setDanger(true)}>Irreversible confirm</Button>
        <Tooltip content="1,234,567.89 USDT"><Button variant="ghost">Tooltip (hover or focus)</Button></Tooltip>
        <Menu
          trigger={<Button>Menu</Button>}
          entries={[{ kind: 'item', label: 'Security', onSelect: () => undefined }, { kind: 'item', label: 'API keys', onSelect: () => undefined }, { kind: 'separator' }, { kind: 'item', label: 'Log out', danger: true, onSelect: () => undefined }]}
        />
      </Row>
      <Row>
        {TOASTS.map((kind) => <Button key={kind} size="sm" onClick={() => toast({ kind, title: `Toast: ${kind}`, description: 'Order 1001 · 0.200 BTC @ 65,124.50' })}>toast {kind}</Button>)}
      </Row>
      <Dialog open={dialog} onOpenChange={setDialog} title="Adjust leverage" description="Maximum notional at 10x: 250,000 USDT" footer={<Button variant="primary" onClick={() => setDialog(false)}>{t('action.confirm')}</Button>}>
        <NumberInput label="Leverage" value="10" onChange={() => undefined} scale={0} step={1n} suffix="x" />
      </Dialog>
      <ConfirmDialog open={confirm} onOpenChange={setConfirm} title="Transfer 500 USDT" confirmLabel="Transfer" onConfirm={() => setConfirm(false)}>
        <p>500.00 USDT moves from the funding account to the trading account.</p>
      </ConfirmDialog>
      <ConfirmDialog open={danger} onOpenChange={setDanger} title="Freeze account" confirmLabel="Freeze account" danger onConfirm={() => setDanger(false)}>
        <p>You will be logged out everywhere and all API keys will be revoked. This cannot be undone here.</p>
      </ConfirmDialog>
    </>
  )
}

function Templates() {
  const [page, setPage] = useState(1)
  const [asset, setAsset] = useState('all')
  const [confirm, setConfirm] = useState(false)
  return (
    <>
      <h3>Template 1 · data table page</h3>
      <div className="sample-frame">
        <DataTablePage
          title="Order history"
          description="Regular-density page: content has a maximum width"
          filters={<><Select label="Asset" size="sm" value={asset} onChange={setAsset} options={[{ value: 'all', label: 'All' }, { value: 'usdt', label: 'USDT' }]} /><Select label="Status" size="sm" value="any" onChange={() => undefined} options={[{ value: 'any', label: 'Any status' }]} /></>}
          notice={<Notice kind="warn" title="Data is incomplete">Some entries in this range are still being recorded.</Notice>}
          table={<DataTable label="Order history" columns={COLUMNS} rows={ROWS} rowKey={(r) => r.id} />}
          pagination={<Pagination page={page} hasPrev={page > 1} hasNext={page < 3} onPrev={() => setPage(page - 1)} onNext={() => setPage(page + 1)} />}
        />
      </div>
      <h3>Template 2 · form page</h3>
      <div className="sample-frame">
        <FormPage
          title="Change password"
          description="Single column, one main task per screen"
          onSubmit={(e) => e.preventDefault()}
          feedback={<Notice kind="danger" title="The current password is wrong">Check it and try again.</Notice>}
          footer={<Button type="submit" variant="primary" size="lg" wide>Change password</Button>}
        >
          <FormSection>
            <TextInput label="Current password" type="password" defaultValue="secret-old" autoComplete="off" />
            <TextInput label="New password" type="password" defaultValue="secret-new" autoComplete="off" hint="8–128 characters" />
          </FormSection>
          <Notice kind="warn">All sessions are logged out and every API key is revoked.</Notice>
        </FormPage>
      </div>
      <h3>Template 3 · confirmation dialog</h3>
      <Row><Button onClick={() => setConfirm(true)}>Open the confirmation template</Button></Row>
      <ConfirmDialog open={confirm} onOpenChange={setConfirm} title="Cancel all orders" confirmLabel="Cancel 12 orders" onConfirm={() => setConfirm(false)}>
        <p>All 12 open orders on BTC/USDT will be cancelled. Filled quantities are not affected.</p>
      </ConfirmDialog>
      <h3>Template 4 · trade panel shell (title bar, internal scroll, five states)</h3>
      <div className="sample-panels">
        <Panel title="Positions" actions={<span>marked to mark price</span>} flush>
          <DataTable label="Positions" columns={COLUMNS} rows={[...ROWS, ...ROWS.map((r) => ({ ...r, id: `${r.id}b` })), ...ROWS.map((r) => ({ ...r, id: `${r.id}c` }))]} rowKey={(r) => r.id} />
        </Panel>
        {PANEL_STATES.map((s) => <Panel key={s.name} title={s.name} state={s.state} />)}
      </div>
    </>
  )
}

export default function ComponentSamples() {
  usePageTitle('Component samples')
  const [tab, setTab] = useState('positions')
  return (
    <main className="samples" data-testid="component-samples">
      <header className="samples-head">
        <h1>Component samples</h1>
        <Toolbar />
      </header>

      <Section id="tokens" title="Colours and type">
        <Row>{SWATCHES.map((v) => <span key={v} className="sample-swatch" style={{ background: `var(${v})` }}><code>{v}</code></span>)}</Row>
        <Row>{TEXTS.map((v) => <span key={v} style={{ color: `var(${v})` }}>{v} 65,124.50 訂單簿</span>)}</Row>
        {SIZES.map(([fs, lh]) => <p key={fs} style={{ fontSize: `var(${fs})`, lineHeight: `var(${lh})` }}>{fs} · Order book 訂單簿 <span className="num">0123456789.50</span></p>)}
      </Section>

      <Section id="buttons" title="Buttons"><Buttons /></Section>
      <Section id="inputs" title="Inputs, number inputs, select, checkbox"><Inputs /></Section>

      <Section id="tabs" title="Tabs">
        <Tabs label="Bottom tabs" value={tab} onChange={setTab} extra="Latest 500 only" items={[{ value: 'positions', label: 'Positions', badge: 2 }, { value: 'orders', label: 'Open orders', badge: 12 }, { value: 'history', label: 'Order history' }, { value: 'fills', label: 'Trades', disabled: true }]} />
        <Tabs variant="segment" label="Side" value="buy" onChange={() => undefined} items={[{ value: 'buy', label: 'Buy' }, { value: 'sell', label: 'Sell' }]} />
      </Section>

      <Section id="numbers" title="Numbers and tags (colour is never the only signal)">
        <Row>
          <Num value="1.25%" signed /><Num value="-0.80%" signed /><Num value="0.00%" signed /><Num value={null} />
          <Num value="65,124.50" direction="up" /><Num value="65,124.50" direction="down" />
          <LocalTime tsNs={1_791_378_193_971_207_000n} showZone />
        </Row>
        <Row>{(['neutral', 'accent', 'ok', 'up', 'down', 'buy', 'sell', 'warn', 'danger'] as const).map((tone) => <Tag key={tone} tone={tone}>{tone}</Tag>)}</Row>
      </Section>

      <Section id="notices" title="Notices">
        <Notice kind="info" title="Limit order">There is no market order; closing uses a reduce-only limit order at the best opposite price.</Notice>
        <Notice kind="success" title="Email verified">You can place orders now.</Notice>
        <Notice kind="warn" title="Mark price is missing" action={<Button size="sm">Retry</Button>}>Risk figures cannot be computed right now.</Notice>
        <Notice kind="danger" title="Liquidation in progress">Your positions are being reduced by the risk engine.</Notice>
        <ErrorNotice error={SAMPLE_ERROR} onRetry={() => undefined} />
      </Section>

      <Section id="states" title="Data states">
        <div className="sample-grid">
          <div className="sample-box"><Skeleton rows={4} /></div>
          <div className="sample-box"><EmptyState /></div>
          <div className="sample-box"><ErrorState onRetry={() => undefined} /></div>
          <div className="sample-box"><StaleState /></div>
          <div className="sample-box"><UnavailableState /></div>
        </div>
      </Section>

      <Section id="overlays" title="Dialogs, tooltip, menu, toasts"><Overlays /></Section>
      <Section id="templates" title="Layout templates"><Templates /></Section>
    </main>
  )
}
