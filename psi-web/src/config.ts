import type { Domain } from './types'

export const servicePaths: Record<Domain, string | undefined> = {
  psi: import.meta.env.VITE_PSI_PATH || '/api/v1',
  finance: import.meta.env.VITE_FINANCE_PATH || undefined,
}
export const audiences: Record<Domain, string> = { psi: 'psi-api', finance: 'finance-api' }
export const serviceNames: Record<Domain, string> = { psi: '进销存', finance: '财务' }
export const oidcClientId: string = import.meta.env.VITE_OIDC_CLIENT_ID || 'psi-web'
export const issuers = {
  account: new URL(import.meta.env.VITE_ACCOUNT_ISSUER || window.location.origin).href.replace(/\/$/, ''),
}
