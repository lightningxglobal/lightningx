import { useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import {
  INDICATOR_KINDS, MAX_INDICATOR_PERIOD, parseIndicatorPeriods,
  type IndicatorKind, type IndicatorSettings,
} from '../../shared/prefs/chartIndicators'
import { Button, Checkbox, Dialog, TextInput } from '../../shared/ui'

interface Props {
  settings: IndicatorSettings
  onSave: (settings: IndicatorSettings) => void
}

export function IndicatorControl({ settings, onSave }: Props) {
  const { t } = useTranslation('market')
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button size="sm" onClick={() => setOpen(true)}>{t('indicators.title')}</Button>
      {open && (
        <Dialog open onOpenChange={setOpen} title={t('indicators.title')} description={t('indicators.help', { max: MAX_INDICATOR_PERIOD })}>
          <IndicatorForm settings={settings} onCancel={() => setOpen(false)} onSave={(next) => { onSave(next); setOpen(false) }} />
        </Dialog>
      )}
    </>
  )
}

function IndicatorForm({ settings, onSave, onCancel }: Props & { onCancel: () => void }) {
  const { t } = useTranslation('market')
  const [enabled, setEnabled] = useState(settings)
  const [draft, setDraft] = useState<Record<IndicatorKind, string>>(() => ({
    ma: settings.ma.periods.join(', '), ema: settings.ema.periods.join(', '),
    macd: settings.macd.periods.join(', '), kdj: settings.kdj.periods.join(', '),
  }))
  const [invalid, setInvalid] = useState<IndicatorKind[]>([])

  function apply(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const next = { ...enabled }
    const errors: IndicatorKind[] = []
    for (const kind of INDICATOR_KINDS) {
      const periods = parseIndicatorPeriods(kind, draft[kind])
      if (periods === null) errors.push(kind)
      else next[kind] = { ...next[kind], periods }
    }
    setInvalid(errors)
    if (errors.length === 0) onSave(next)
  }

  return (
    <form onSubmit={apply} className="indicator-form">
      {INDICATOR_KINDS.map((kind) => (
        <div className="indicator-setting" key={kind}>
          <Checkbox label={t(`indicators.names.${kind}`)} checked={enabled[kind].enabled}
            onChange={(checked) => setEnabled((current) => ({ ...current, [kind]: { ...current[kind], enabled: checked } }))} />
          <TextInput label={t(`indicators.params.${kind}`)} value={draft[kind]} numeric maxLength={24}
            onChange={(event) => setDraft((current) => ({ ...current, [kind]: event.target.value }))}
            error={invalid.includes(kind) ? t(`indicators.invalid.${kind}`) : undefined} />
        </div>
      ))}
      <div className="indicator-actions">
        <Button type="button" onClick={onCancel}>{t('indicators.cancel')}</Button>
        <Button type="submit" variant="primary">{t('indicators.apply')}</Button>
      </div>
    </form>
  )
}
