import { agentPreferencesPath } from './config'

const workbenchPaths = new Set(['/', '/warehouse/inventory', '/warehouse', '/quality', '/catalog', '/purchasing/receipts', '/sales', '/finance', '/finance/operations', '/activation', '/password/reset', '/access', '/access/accounts', '/access/organizations', '/access/inventory-members', '/access/finance-members', '/agent', agentPreferencesPath])
const scopedFilters = ['warehouse', 'sku', 'quality', 'order', 'receipt', 'purchase_return', 'shipment', 'sales_return', 'instruction', 'payout_order', 'conversation']
let accepted = { href: location.href, index: 0 }

export function isWorkbenchPath(path: string): boolean {
  return workbenchPaths.has(path)
}

export function clearScopedFilters(url: URL): void {
  for (const key of scopedFilters) url.searchParams.delete(key)
}

export function acceptLocation(): void {
  const index = history.state?.workbenchIndex
  accepted = { href: location.href, index: Number.isSafeInteger(index) ? index : accepted.index }
  if (index !== accepted.index) history.replaceState({ workbenchIndex: accepted.index }, '', accepted.href)
}

export function navigate(url: URL, mode: 'push' | 'replace' = 'replace'): void {
  if (url.href === location.href && url.href === accepted.href) return
  const index = accepted.index + (mode === 'push' ? 1 : 0)
  if (mode === 'push') history.pushState({ workbenchIndex: index }, '', url)
  else history.replaceState({ workbenchIndex: index }, '', url)
  accepted = { href: url.href, index }
}

export function locationChanged(): boolean {
  const previous = new URL(accepted.href)
  return location.pathname !== previous.pathname || location.search !== previous.search
}

export function restoreAcceptedLocation(): void {
  const index = history.state?.workbenchIndex
  if (Number.isSafeInteger(index) && index !== accepted.index) history.go(accepted.index - index)
  else navigate(new URL(accepted.href), 'push')
}
