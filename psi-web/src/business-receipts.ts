const storageKey = 'psi-workbench-pending-writes'
const retentionMs = 7 * 24 * 60 * 60 * 1000
const maximumRecords = 32

interface Record {
  digest: string
  key: string
  created: number
}

export function businessReceiptStorage(): Storage | undefined {
  try { return window.sessionStorage }
  catch { return undefined }
}

function records(storage: Storage): Record[] {
  try {
    const stored: unknown = JSON.parse(storage.getItem(storageKey) || '[]')
    if (!Array.isArray(stored)) return []
    const now = Date.now()
    return stored.filter(row => row && typeof row.digest === 'string' && typeof row.key === 'string'
      && Number.isFinite(row.created) && row.created <= now && now - row.created < retentionMs)
      .slice(-maximumRecords)
  }
  catch { return [] }
}

function save(storage: Storage, list: Record[]): void {
  try { storage.setItem(storageKey, JSON.stringify(list.slice(-maximumRecords))) }
  catch { /* In-page retries still use the key held by the caller. */ }
}

export async function claimBusinessReceipt(storage: Storage, context: readonly string[], body: string, key: string) {
  const hash = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(JSON.stringify([...context, body])))
  const digest = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, '0')).join('')
  const list = records(storage)
  const previous = list.find(item => item.digest === digest)
  const selected = previous ?? { digest, key, created: Date.now() }
  if (!previous) save(storage, [...list, selected])
  return {
    key: selected.key,
    recovered: !!previous,
    settle() {
      save(storage, records(storage).filter(item => item.digest !== digest || item.key !== selected.key))
    },
  }
}

export function clearBusinessReceipts(storage: Storage): void {
  try { storage.removeItem(storageKey) }
  catch { /* Storage may be disabled. */ }
}
