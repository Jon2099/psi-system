import type { Domain } from './types'

export const servicePaths: Record<Domain, string | undefined> = {
  psi: (import.meta.env.VITE_PSI_PATH ?? '/api/v1') || undefined,
  finance: import.meta.env.VITE_FINANCE_PATH || undefined,
  account: (import.meta.env.VITE_ACCOUNT_ADMIN_PATH ?? '/admin/v1') || undefined,
}
export const audiences: Record<Domain, string> = { psi: 'psi-api', finance: 'finance-api', account: 'psi-account-admin' }
export const serviceNames: Record<Domain, string> = { psi: '进销存', finance: '财务', account: '账号管理' }
export const oidcClientId: string = import.meta.env.VITE_OIDC_CLIENT_ID || 'psi-web'
export const issuers = {
  account: new URL(import.meta.env.VITE_ACCOUNT_ISSUER || window.location.origin).href.replace(/\/$/, ''),
}

export const agentPath: string | undefined = import.meta.env.VITE_AGENT_PATH || undefined
export const agentPreferencesPath = '/agent/preferences'
export const agentAudience = 'agent-api'
export const agentScopes: string = import.meta.env.VITE_AGENT_SCOPES || [
  'psi.inventory.read', 'psi.lot.read', 'psi.order.read', 'psi.member.read', 'finance.items.read',
  'finance.allocations.read', 'finance.instructions.read', 'finance.differences.read', 'finance.member.read',
  'account.self.read',
].join(' ')
