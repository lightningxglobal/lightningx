// 由 scripts/gen-features.mjs 从 services/admin/contracts/features.json 生成，不要手改（npm run check 会比对）。
export const FEATURE_IDS = ['base', 'trade.stop', 'trade.resume', 'settlement', 'mark', 'mark.override', 'account.restrict', 'position.close', 'tier.pin', 'instrument.manage', 'instrument.endpoints', 'user.freeze', 'funds.adjust', 'funds.release', 'funds.close', 'risk.view', 'reconcile.view', 'sysacct', 'pending.cancel', 'audit', 'iam', 'later.read', 'admission', 'admission.account', 'matcher'] as const

export type FeatureId = (typeof FEATURE_IDS)[number]

export type FeatureTier = 'none' | 'read' | 'write'

export interface FeatureDef {
  group: string
  // R：read 档授予；W：write 档在 R 之上追加。
  read: readonly string[]
  write: readonly string[]
  readOnly: boolean
  writeOnly: boolean
  noGrant: boolean
  compiledOnly: boolean
}

export const FEATURES: Readonly<Record<FeatureId, FeatureDef>> = {
  'base': { group: 'overview', read: ['state.read'], write: [], readOnly: true, writeOnly: false, noGrant: false, compiledOnly: false },
  'trade.stop': { group: 'trade-control', read: ['state.read'], write: ['trading.halt', 'trading.close_only', 'service.close', 'subsystem.pause'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'trade.resume': { group: 'trade-control', read: ['state.read'], write: ['trading.resume', 'service.open', 'subsystem.resume'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'settlement': { group: 'trade-control', read: ['state.read'], write: ['settlement.set'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'mark': { group: 'price', read: ['state.read'], write: ['mark.set'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'mark.override': { group: 'price', read: ['state.read'], write: ['mark.override'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'account.restrict': { group: 'accounts', read: ['state.read'], write: ['account.status.set', 'account.disposition.set', 'liquidation.retry'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'position.close': { group: 'accounts', read: ['state.read'], write: ['position.close'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'tier.pin': { group: 'accounts', read: ['state.read'], write: ['tier.pin'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'instrument.manage': { group: 'accounts', read: ['state.read'], write: ['instrument.bootstrap', 'instrument.asset.register', 'instrument.register', 'instrument.list', 'instrument.update', 'instrument.delist'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'instrument.endpoints': { group: 'accounts', read: ['state.read'], write: ['instrument.endpoints'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'user.freeze': { group: 'accounts', read: ['state.read'], write: ['user.freeze', 'user.kyc', 'user.unfreeze'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'funds.adjust': { group: 'funds-risk', read: ['state.read'], write: ['ledger.adjust', 'insurance.fund'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'funds.release': { group: 'funds-risk', read: ['state.read'], write: ['ledger.release_restricted'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'funds.close': { group: 'funds-risk', read: ['state.read'], write: ['funds.close'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'risk.view': { group: 'funds-risk', read: ['risk.read'], write: [], readOnly: true, writeOnly: false, noGrant: false, compiledOnly: false },
  'reconcile.view': { group: 'funds-risk', read: ['reconcile.read'], write: [], readOnly: true, writeOnly: false, noGrant: false, compiledOnly: false },
  'sysacct': { group: 'system-accounts', read: ['state.read'], write: ['system.account.open'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'pending.cancel': { group: 'pending-audit', read: ['state.read'], write: ['pending.cancel'], readOnly: false, writeOnly: true, noGrant: false, compiledOnly: false },
  'audit': { group: 'pending-audit', read: ['audit.read'], write: [], readOnly: true, writeOnly: false, noGrant: false, compiledOnly: false },
  'iam': { group: 'access', read: ['iam.read'], write: ['iam.write'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: true },
  'later.read': { group: 'reserved', read: ['ledger.read'], write: [], readOnly: true, writeOnly: false, noGrant: true, compiledOnly: false },
  'admission': { group: 'trade-control', read: ['admission.read'], write: ['admission.write'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'admission.account': { group: 'trade-control', read: ['admission.account.read'], write: ['admission.account.write'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
  'matcher': { group: 'trade-control', read: ['matcher.read'], write: ['matcher.write'], readOnly: false, writeOnly: false, noGrant: false, compiledOnly: false },
}

// 编译角色的声明表：功能项 → 档位（缺省＝none）。
export const ROLE_FEATURES: Readonly<Record<string, Readonly<Partial<Record<FeatureId, FeatureTier>>>>> = {
  'account-admin': { 'base': 'read', 'account.restrict': 'write', 'user.freeze': 'write', 'pending.cancel': 'write' },
  'adjuster': { 'base': 'read', 'funds.adjust': 'write', 'pending.cancel': 'write' },
  'auditor': { 'base': 'read', 'audit': 'read' },
  'emergency-stopper': { 'base': 'read', 'trade.stop': 'write', 'pending.cancel': 'write' },
  'funds-closer': { 'base': 'read', 'funds.close': 'write' },
  'iam-reader': { 'base': 'read', 'iam': 'read' },
  'instrument-admin': { 'base': 'read', 'instrument.manage': 'write', 'instrument.endpoints': 'write', 'pending.cancel': 'write' },
  'mark-operator': { 'base': 'read', 'mark': 'write', 'pending.cancel': 'write' },
  'mark-overrider': { 'base': 'read', 'mark.override': 'write' },
  'position-closer': { 'base': 'read', 'position.close': 'write', 'pending.cancel': 'write', 'risk.view': 'read' },
  'restricted-releaser': { 'base': 'read', 'funds.release': 'write', 'pending.cancel': 'write' },
  'resumer': { 'base': 'read', 'trade.resume': 'write', 'pending.cancel': 'write' },
  'risk-reader': { 'base': 'read', 'risk.view': 'read' },
  'settler': { 'base': 'read', 'settlement': 'write', 'pending.cancel': 'write' },
  'super-admin': { 'base': 'read', 'trade.stop': 'write', 'trade.resume': 'write', 'settlement': 'write', 'mark': 'write', 'mark.override': 'write', 'account.restrict': 'write', 'position.close': 'write', 'tier.pin': 'write', 'instrument.manage': 'write', 'instrument.endpoints': 'write', 'user.freeze': 'write', 'funds.adjust': 'write', 'funds.release': 'write', 'funds.close': 'write', 'risk.view': 'read', 'reconcile.view': 'read', 'sysacct': 'write', 'pending.cancel': 'write', 'audit': 'read', 'iam': 'write', 'admission': 'write', 'admission.account': 'write', 'matcher': 'write' },
  'system-account-operator': { 'base': 'read', 'sysacct': 'write' },
  'tier-pinner': { 'base': 'read', 'tier.pin': 'write', 'pending.cancel': 'write', 'risk.view': 'read' },
}
