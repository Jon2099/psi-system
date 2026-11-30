import type { Domain } from './types'

type StorageAccess = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>
type Source = Domain | 'agent'

interface AuthorizationIdentity {
  generation: string
  subject: string
  sessionId: string
}

interface RememberedAuthorizations extends AuthorizationIdentity {
  business: Partial<Record<Domain, string>>
  agent: Record<string, string>
}

export const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i
const domains: Domain[] = ['psi', 'finance', 'account']
const legacyKey = 'psi-oidc-grants'

function isUuid(value: unknown): value is string {
  return typeof value === 'string' && uuid.test(value)
}

export function authorizationMemory(
  durable: StorageAccess | undefined, tab: StorageAccess | undefined,
  issuer: string, clientId: string, currentGeneration: () => string,
) {
  const key = `${legacyKey}:${encodeURIComponent(issuer)}:${encodeURIComponent(clientId)}`

  function read(storage: StorageAccess | undefined, storageKey: string): RememberedAuthorizations | undefined {
    try {
      const state = JSON.parse(storage?.getItem(storageKey) ?? 'null')
      if (state?.generation !== currentGeneration() || !isUuid(state.subject) || !isUuid(state.sessionId)) return
      const { generation, subject, sessionId } = state
      const business: RememberedAuthorizations['business'] = {}
      const agent: RememberedAuthorizations['agent'] = {}
      for (const domain of domains) {
        const grant = state.business?.[domain]
        if (isUuid(grant)) business[domain] = grant
      }
      for (const [organization, grant] of Object.entries(state.agent ?? {})) {
        if (isUuid(organization) && isUuid(grant)) agent[organization] = grant
      }
      return { generation, subject, sessionId, business, agent }
    }
    catch { /* Unavailable or malformed browser storage leaves the page signed out. */ }
  }

  function write(storage: StorageAccess | undefined, storageKey: string, state: RememberedAuthorizations): boolean {
    if (!storage) return false
    try {
      storage.setItem(storageKey, JSON.stringify(state))
      return true
    }
    catch { return false }
  }

  function remove(storage: StorageAccess | undefined, storageKey: string): void {
    try { storage?.removeItem(storageKey) }
    catch { /* The session is still checked by the account center. */ }
  }

  function remembered(): RememberedAuthorizations | undefined {
    return read(tab, key) ?? read(durable, key) ?? read(tab, legacyKey)
  }

  function clearTab(): void {
    remove(tab, key)
    remove(tab, legacyKey)
  }

  return {
    remembered,
    remember(source: Source, { generation, subject, sessionId }: AuthorizationIdentity, grant: string, organization?: string): void {
      if (generation !== currentGeneration() || !isUuid(subject) || !isUuid(sessionId) || !isUuid(grant)) return
      let state = remembered()
      if (!state || state.subject !== subject || state.sessionId !== sessionId) {
        state = { generation, subject, sessionId, business: {}, agent: {} }
      }
      if (source === 'agent') {
        if (!isUuid(organization)) return
        state.agent[organization] = grant
      }
      else state.business[source] = grant
      if (write(durable, key, state)) clearTab()
      else if (write(tab, key, state)) remove(tab, legacyKey)
    },
    forget(source: Source, grant: string, organization?: string): void {
      for (const [storage, storageKey] of [[durable, key], [tab, key], [tab, legacyKey]] as const) {
        const state = read(storage, storageKey)
        if (!state) continue
        if (source === 'agent') {
          if (!isUuid(organization) || state.agent[organization] !== grant) continue
          delete state.agent[organization]
        }
        else {
          if (state.business[source] !== grant) continue
          delete state.business[source]
        }
        write(storage, storageKey, state)
      }
    },
    clearTab,
    clear(): void {
      remove(durable, key)
      clearTab()
    },
  }
}
