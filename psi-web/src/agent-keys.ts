// @env browser

interface KeyScope {
  issuer: string
  clientId: string
  organization: string
}

export interface GrantScope {
  subject: string
  sessionId: string
  grantId: string
}

interface KeyRecord extends KeyScope {
  state: string
  keys: CryptoKeyPair
  expiresAt: number
  grant?: GrantScope
}

export const authorizationLifetime = 10 * 60_000
// The account service caps a login session, including its refresh grants, at one day.
const grantLifetime = 24 * 60 * 60_000
const database = 'psi-agent-authorization'
const store = 'keys'

export class AgentKeyUnavailable extends Error {
  constructor() { super('经营对话签名密钥已失效，请重新授权。') }
}

function open(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(database, 1)
    request.onupgradeneeded = () => {
      request.result.createObjectStore(store, { keyPath: 'state' }).createIndex('expiresAt', 'expiresAt')
    }
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error)
  })
}

async function access<T>(mode: IDBTransactionMode, run: (
  keys: IDBObjectStore, complete: (result: T) => void, fail: (error: unknown) => void,
) => void): Promise<T> {
  const db = await open()
  try {
    return await new Promise<T>((resolve, reject) => {
      const tx = db.transaction(store, mode)
      let result: T
      tx.oncomplete = () => resolve(result)
      tx.onabort = () => reject(tx.error || new AgentKeyUnavailable())
      run(tx.objectStore(store), (value) => { result = value }, (error) => {
        reject(error)
        tx.abort()
      })
    })
  }
  finally { db.close() }
}

function matches(record: KeyRecord | undefined, scope: KeyScope): record is KeyRecord {
  return !!record && record.expiresAt > Date.now()
    && record.issuer === scope.issuer && record.clientId === scope.clientId && record.organization === scope.organization
    && record.keys?.privateKey instanceof CryptoKey && !record.keys.privateKey.extractable
    && record.keys.publicKey instanceof CryptoKey
}

export class AgentKey {
  constructor(private state: string, private scope: KeyScope) {}

  save(keys: CryptoKeyPair, createdAt: number): Promise<void> {
    return access('readwrite', (records, complete) => {
      const expired = records.index('expiresAt').openKeyCursor(IDBKeyRange.upperBound(Date.now()))
      expired.onsuccess = () => {
        const entry = expired.result
        if (entry) {
          records.delete(entry.primaryKey)
          entry.continue()
        }
        else {
          records.add({ ...this.scope, state: this.state, keys, expiresAt: createdAt + authorizationLifetime })
          complete(undefined)
        }
      }
    })
  }

  pending(): Promise<CryptoKeyPair> {
    return access('readonly', (records, complete, fail) => {
      const request = records.get(this.state)
      request.onsuccess = () => {
        const record: KeyRecord | undefined = request.result
        if (!matches(record, this.scope) || record.grant) fail(new AgentKeyUnavailable())
        else complete(record.keys)
      }
    })
  }

  activate(grant: GrantScope): Promise<void> {
    return access('readwrite', (records, complete, fail) => {
      const request = records.get(this.state)
      request.onsuccess = () => {
        const record: KeyRecord | undefined = request.result
        if (!matches(record, this.scope) || record.grant) fail(new AgentKeyUnavailable())
        else {
          records.put({ ...record, grant, expiresAt: Date.now() + grantLifetime })
          complete(undefined)
        }
      }
    })
  }

  async check(grant: GrantScope): Promise<void> {
    const available = await access<boolean>('readonly', (records, complete) => {
      const request = records.get(this.state)
      request.onsuccess = () => {
        const record: KeyRecord | undefined = request.result
        complete(matches(record, this.scope)
          && record.grant?.grantId === grant.grantId
          && record.grant.subject === grant.subject
          && record.grant.sessionId === grant.sessionId)
      }
    })
    if (!available) throw new AgentKeyUnavailable()
  }

  remove(): Promise<void> {
    return access('readwrite', (records, complete) => {
      records.delete(this.state)
      complete(undefined)
    })
  }
}
