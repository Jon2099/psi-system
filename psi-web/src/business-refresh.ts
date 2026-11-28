import type { Credential } from './types'

interface Refreshed {
  accessToken: string
  expiresAt: number
  refreshToken?: string
}

export const businessRenewalLead = 30_000

export function enableBusinessRefresh(
  credential: Credential,
  refresh: string | undefined,
  redeem: (token: string, signal: AbortSignal) => Promise<Refreshed>,
): Credential {
  let refreshing: Promise<void> | undefined
  credential.canRenew = () => !!refresh || !!refreshing
  credential.renew = async (session, rejectedToken) => {
    session.throwIfAborted()
    if (rejectedToken !== undefined && credential.accessToken !== rejectedToken) return
    if (rejectedToken === undefined && credential.expiresAt > Date.now() + businessRenewalLead) return
    if (!refreshing && refresh) {
      const old = refresh
      const previousExpiry = credential.expiresAt
      // A lost response can have rotated the token. Never replay the old token.
      refresh = undefined
      refreshing = (async () => {
        const signal = AbortSignal.any([session, AbortSignal.timeout(12_000)])
        const next = await redeem(old, signal)
        signal.throwIfAborted()
        credential.accessToken = next.accessToken
        credential.expiresAt = next.expiresAt
        // At the session's absolute expiry a fresh grant cannot extend the deadline.
        if (next.expiresAt > Date.now() + businessRenewalLead || next.expiresAt > previousExpiry + 1000) {
          refresh = next.refreshToken
        }
      })().finally(() => { refreshing = undefined })
    }
    await refreshing
  }
  return credential
}
