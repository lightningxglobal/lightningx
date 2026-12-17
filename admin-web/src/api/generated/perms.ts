// 由 scripts/gen-perms.mjs 从 services/admin/contracts/permissions.json 生成，不要手改（npm run check 会比对）。
export const PERMISSIONS = ['service.close', 'service.open', 'account.status.set', 'mark.set', 'state.read', 'pending.cancel', 'trading.halt', 'trading.resume', 'trading.close_only', 'settlement.set', 'ledger.adjust', 'insurance.fund', 'liquidation.retry', 'mark.override', 'ledger.read', 'reconcile.read', 'risk.read', 'system.account.open', 'user.freeze', 'account.disposition.set', 'user.kyc', 'user.unfreeze', 'ledger.release_restricted', 'funds.close', 'audit.read', 'iam.read', 'iam.write', 'subsystem.pause', 'subsystem.resume', 'position.close', 'tier.pin', 'instrument.register', 'instrument.list', 'instrument.update', 'instrument.delist', 'instrument.endpoints', 'instrument.bootstrap', 'instrument.asset.register', 'admission.read', 'admission.write', 'admission.account.read', 'admission.account.write', 'matcher.read', 'matcher.write'] as const

export type Permission = (typeof PERMISSIONS)[number]

export const ROLE_NAMES = ['account-admin', 'adjuster', 'auditor', 'emergency-stopper', 'funds-closer', 'iam-reader', 'instrument-admin', 'mark-operator', 'mark-overrider', 'position-closer', 'restricted-releaser', 'resumer', 'risk-reader', 'settler', 'super-admin', 'system-account-operator', 'tier-pinner'] as const

export type RoleName = (typeof ROLE_NAMES)[number]

export const ROLES: Readonly<Record<RoleName, readonly Permission[]>> = {
  'account-admin': ['account.status.set', 'account.disposition.set', 'liquidation.retry', 'user.freeze', 'user.kyc', 'user.unfreeze', 'state.read', 'pending.cancel'],
  'adjuster': ['ledger.adjust', 'insurance.fund', 'state.read', 'pending.cancel'],
  'auditor': ['audit.read', 'state.read'],
  'emergency-stopper': ['trading.halt', 'trading.close_only', 'service.close', 'subsystem.pause', 'state.read', 'pending.cancel'],
  'funds-closer': ['funds.close', 'state.read'],
  'iam-reader': ['iam.read', 'state.read'],
  'instrument-admin': ['instrument.bootstrap', 'instrument.asset.register', 'instrument.register', 'instrument.list', 'instrument.update', 'instrument.delist', 'instrument.endpoints', 'state.read', 'pending.cancel'],
  'mark-operator': ['mark.set', 'state.read', 'pending.cancel'],
  'mark-overrider': ['mark.override', 'state.read'],
  'position-closer': ['position.close', 'state.read', 'pending.cancel', 'risk.read'],
  'restricted-releaser': ['ledger.release_restricted', 'state.read', 'pending.cancel'],
  'resumer': ['trading.resume', 'service.open', 'subsystem.resume', 'state.read', 'pending.cancel'],
  'risk-reader': ['risk.read', 'state.read'],
  'settler': ['settlement.set', 'state.read', 'pending.cancel'],
  'super-admin': ['service.close', 'service.open', 'account.status.set', 'mark.set', 'state.read', 'pending.cancel', 'trading.halt', 'trading.resume', 'trading.close_only', 'settlement.set', 'ledger.adjust', 'insurance.fund', 'liquidation.retry', 'mark.override', 'ledger.read', 'reconcile.read', 'risk.read', 'system.account.open', 'user.freeze', 'account.disposition.set', 'user.kyc', 'user.unfreeze', 'ledger.release_restricted', 'funds.close', 'audit.read', 'iam.read', 'iam.write', 'subsystem.pause', 'subsystem.resume', 'position.close', 'tier.pin', 'instrument.register', 'instrument.list', 'instrument.update', 'instrument.delist', 'instrument.endpoints', 'instrument.bootstrap', 'instrument.asset.register', 'admission.read', 'admission.write', 'admission.account.read', 'admission.account.write', 'matcher.read', 'matcher.write'],
  'system-account-operator': ['system.account.open', 'state.read'],
  'tier-pinner': ['tier.pin', 'risk.read', 'state.read', 'pending.cancel'],
}
