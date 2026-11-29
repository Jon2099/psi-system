<script setup lang="ts">
import type { Mutation, Query } from './api'
import type { AgentCredential, Context } from './agent-api'
import type { Access, Credential, Domain, Organization, Workspace } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message, request } from './api'
import { AgentApi, agentError } from './agent-api'
import { AgentKeyUnavailable } from './agent-keys'
import { businessReceiptStorage, claimBusinessReceipt, clearBusinessReceipts } from './business-receipts'
import { businessRenewalLead } from './business-refresh'
import { AuthorizationResumeRejected, AuthorizationWindowError, authorizeAdditional, authorizeAgent, beginLogout, forgetAuthorization, forgetSession, handleCallback, handleLogoutCallback, hasPendingLogout, logoutGeneration, logoutGenerationKey, recordLogout, rememberedAuthorizations, rememberedDomain, rememberAuthorization, rememberSession, resumeBusiness, signIn, signOut } from './auth'
import { agentPath, agentPreferencesPath, serviceNames, servicePaths } from './config'
import { acceptLocation, clearScopedFilters, isWorkbenchPath, locationChanged, navigate, restoreAcceptedLocation } from './navigation'
import AgentView from './AgentView.vue'
import AccountPassword from './AccountPassword.vue'
import { accountResources } from './account-operations'
import { financeResources } from './finance-operations'
import OperationsPanel from './OperationsPanel.vue'
import { warehouseResources } from './stock-operations'
import { qualityResources } from './quality-operations'
import MemberOperations from './MemberOperations.vue'
import FinanceAccess from './FinanceAccess.vue'
import InventoryView from './InventoryView.vue'
import PurchaseReceipts from './PurchaseReceipts.vue'
import SalesFulfillment from './SalesFulfillment.vue'

const availableDomains = (['psi', 'finance'] as const).filter(domain => servicePaths[domain])
const authorizationDomains: Domain[] = servicePaths.account ? [...availableDomains, 'account'] : availableDomains
const credentials = shallowRef<Partial<Record<Domain, Credential>>>({})
const directories = shallowRef<Partial<Record<Domain, Organization[]>>>({})
const failure = shallowRef<Partial<Record<Domain, string>>>({})
const loadingDomains = shallowRef<Domain[]>([])
const orgId = ref(new URLSearchParams(location.search).get('org') || '')
const accountAdminPath = '/access/accounts'
const passwordSetup = ref(location.pathname === '/activation' || location.pathname === '/password/reset')
const resetPassword = ref(location.pathname === '/password/reset')
const domain = ref<Domain>(location.pathname === accountAdminPath ? 'account'
  : (location.pathname.startsWith('/finance') || location.pathname === '/access/finance-members') ? 'finance' : availableDomains[0] ?? 'psi')
const visibleLoginDomains = computed<Domain[]>(() => domain.value === 'account' && servicePaths.account ? ['account'] : availableDomains)
type AgentPage = 'conversation' | 'preferences'
function currentAgentPage(): AgentPage | undefined {
  if (location.pathname === agentPreferencesPath) return 'preferences'
  if (location.pathname === '/agent') return 'conversation'
}
const agentPage = ref(currentAgentPage())
const agentConversation = ref('')
const missingPage = ref(false)
const navigationRevision = ref(0)
const agentPanel = shallowRef<{ context: Context, label: string, trigger: HTMLButtonElement }>()
const wideAgentMedia = window.matchMedia('(min-width: 1280px)')
const wideAgent = ref(wideAgentMedia.matches)
const updateAgentLayout = (event: MediaQueryListEvent) => { wideAgent.value = event.matches }
const dialogMethods = window.HTMLDialogElement?.prototype
const nativeAgentDialog = typeof dialogMethods?.showModal === 'function'
  && typeof dialogMethods.show === 'function' && typeof dialogMethods.close === 'function'
const agentOverPurchase = computed(() => !!agentPanel.value?.trigger.closest('.purchase-dialog[open]'))
const agentPanelMode = computed<'side' | 'modal' | 'inline' | 'page'>(() => {
  if (agentOverPurchase.value) return 'inline'
  if (nativeAgentDialog) return wideAgent.value ? 'side' : 'modal'
  return wideAgent.value ? 'inline' : 'page'
})
const agentCredential = shallowRef<AgentCredential>()
const agentApi = shallowRef<AgentApi>()
const agentWorkspace = shallowRef<Workspace>()
const agentNotice = ref('')
const agentPending = ref(false)
let agentScope = new AbortController()
type PsiModule = 'inventory' | 'purchase' | 'sales' | 'members' | 'warehouse' | 'quality' | 'finance-operations'
const psiPaths: Record<PsiModule, string> = { inventory: '/warehouse/inventory', purchase: '/purchasing/receipts', sales: '/sales', members: '/access/inventory-members', warehouse: '/warehouse', quality: '/quality', 'finance-operations': '/finance/operations' }
function currentPsiModule(): PsiModule {
  if (location.pathname === psiPaths.purchase) return 'purchase'
  if (location.pathname === psiPaths.sales) return 'sales'
  if (location.pathname === psiPaths.warehouse) return 'warehouse'
  if (location.pathname === psiPaths.quality) return 'quality'
  if (location.pathname === psiPaths['finance-operations']) return 'finance-operations'
  if ([psiPaths.members, '/access/finance-members'].includes(location.pathname)) return 'members'
  return 'inventory'
}
const psiModule = ref(currentPsiModule())
const payoutOrder = ref(location.pathname === '/finance' ? new URLSearchParams(location.search).get('payout_order') || '' : '')
const purchasePage = ref<InstanceType<typeof PurchaseReceipts>>()
const financePage = ref<InstanceType<typeof FinanceAccess>>()
const operationsPage = ref<InstanceType<typeof OperationsPanel>>()
const memberPage = ref<InstanceType<typeof MemberOperations>>()
const salesPage = ref<InstanceType<typeof SalesFulfillment>>()

function canLeave(): boolean {
  return (purchasePage.value?.canLeave() ?? true) && (financePage.value?.canLeave() ?? true) && (salesPage.value?.canLeave() ?? true) && (memberPage.value?.canLeave() ?? true) && (operationsPage.value?.canLeave() ?? true)
}
const notice = ref('')
const pending = ref(false)
const logoutState = ref<'redirecting' | 'retry'>()
const initialized = ref(false)
const signedIn = computed(() => Object.keys(credentials.value).length > 0 || !!agentCredential.value)
const accountLabel = computed(() => {
  const issued = Object.values(credentials.value)
  return issued.find(credential => credential?.loginName)?.loginName
    ?? agentCredential.value?.loginName ?? issued[0]?.subject ?? agentCredential.value?.subject
})
let broadcast: BroadcastChannel | undefined
let seenLogout = logoutGeneration()
let session = new AbortController()
let scope = new AbortController()
let expiry: ReturnType<typeof setTimeout> | undefined

const organizations = computed<Workspace[]>(() => {
  const list = new Map<string, Workspace>()
  for (const source of availableDomains) {
    for (const record of directories.value[source] || []) {
      const present = list.get(record.org_id)
      if (present) {
        present.domains.push(source)
        if (present.name === record.org_id && record.name) present.name = record.name
      }
      else {
        list.set(record.org_id, { id: record.org_id, name: record.name || record.org_id, domains: [source] })
      }
    }
  }
  if (agentCredential.value && agentWorkspace.value && !list.has(agentWorkspace.value.id)) {
    list.set(agentWorkspace.value.id, agentWorkspace.value)
  }
  return [...list.values()].sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
})
const workspace = computed(() => organizations.value.find(item => item.id === orgId.value))
const psiAccess = shallowRef<Access>()
const psiAccessPending = ref(false)
const psiAccessError = ref('')
const psiAccessRefresh = ref(0)
const inventoryAccess = computed(() => !!psiAccess.value?.capabilities.includes('inventory.read'))
const purchaseAccess = computed(() => !!psiAccess.value?.capabilities.includes('purchase.read'))
const salesAccess = computed(() => !!psiAccess.value?.capabilities.includes('sales.read'))
const warehouseAccess = computed(() => warehouseResources.some(section => psiAccess.value?.capabilities.includes(section.capability)))
const qualityAccess = computed(() => !!psiAccess.value?.capabilities.includes('inspection.read'))
const memberAccess = computed(() => !!psiAccess.value?.capabilities.includes('member.manage'))
const accountPermissions = shallowRef<Access & { member_id: string }>()
const financePermissions = shallowRef<Access>()
const accountAccess = computed(() => !!accountPermissions.value?.capabilities.includes('account.directory.read'))
const financeMemberAccess = computed(() => !!financePermissions.value?.capabilities.includes('member.directory.read'))
const financeOperationsAccess = computed(() => financeResources.some(section => financePermissions.value?.capabilities.includes(section.capability)))
const financePaymentAccess = ref(false)
const canOpenPurchasePayment = computed(() => financePaymentAccess.value && workspace.value?.domains.includes('psi'))
const financeAccessRefresh = ref(0)

function updateUrl(clearFilters = true, mode: 'push' | 'replace' = 'replace'): void {
  const url = new URL(location.href)
  url.pathname = agentPage.value === 'preferences' ? agentPreferencesPath
    : agentPage.value === 'conversation' ? '/agent'
    : domain.value === 'account' ? accountAdminPath
    : domain.value === 'finance' ? (psiModule.value === 'members' ? '/access/finance-members'
      : psiModule.value === 'finance-operations' ? psiPaths['finance-operations'] : '/finance')
      : psiPaths[psiModule.value]
  if (orgId.value && domain.value !== 'account') url.searchParams.set('org', orgId.value)
  else url.searchParams.delete('org')
  if (clearFilters) clearScopedFilters(url)
  if (agentPage.value && agentConversation.value) url.searchParams.set('conversation', agentConversation.value)
  if (!agentPage.value && domain.value === 'finance' && payoutOrder.value) url.searchParams.set('payout_order', payoutOrder.value)
  else url.searchParams.delete('payout_order')
  navigate(url, mode)
}

function restoreLocation(): void {
  if (!initialized.value) return
  if (!locationChanged()) {
    acceptLocation()
    return
  }
  if (!canLeave()) {
    restoreAcceptedLocation()
    return
  }
  acceptLocation()
  const nextAgentPage = currentAgentPage()
  if (!agentPage.value || !nextAgentPage) {
    scope.abort()
    scope = new AbortController()
  }
  const url = new URL(location.href)
  passwordSetup.value = url.pathname === '/activation' || url.pathname === '/password/reset'
  resetPassword.value = url.pathname === '/password/reset'
  if (nextAgentPage || !isWorkbenchPath(url.pathname) || agentOverPurchase.value) agentPanel.value = undefined
  if (url.pathname !== accountAdminPath && url.searchParams.get('org') !== (orgId.value || null)) {
    clearScopedFilters(url)
    if (orgId.value) url.searchParams.set('org', orgId.value)
    else url.searchParams.delete('org')
    navigate(url)
  }
  missingPage.value = !isWorkbenchPath(url.pathname)
  agentPage.value = nextAgentPage
  psiModule.value = currentPsiModule()
  if (url.pathname === accountAdminPath) domain.value = 'account'
  else if (url.pathname === '/finance' || url.pathname === '/access/finance-members' || url.pathname === psiPaths['finance-operations']) domain.value = 'finance'
  else if (url.pathname === psiPaths[psiModule.value]) domain.value = 'psi'
  else if (url.pathname === '/') domain.value = workspace.value?.domains[0] ?? availableDomains[0] ?? 'psi'
  payoutOrder.value = url.pathname === '/finance' ? url.searchParams.get('payout_order') || '' : ''
  navigationRevision.value += 1
}

function selectOrg(id: string): void {
  if (!canLeave()) {
    const select = document.getElementById('organization') as HTMLSelectElement | null
    if (select) select.value = orgId.value
    return
  }
  scope.abort()
  scope = new AbortController()
  const entry = organizations.value.find(o => o.id === id)
  payoutOrder.value = ''
  orgId.value = entry?.id || ''
  if (entry?.domains.length && !entry.domains.includes(domain.value)) domain.value = entry.domains[0]
  missingPage.value = false
  updateUrl()
}

function chooseDomain(value: Domain, module: PsiModule = 'inventory', order = '', source?: URL): void {
  if (!source && !missingPage.value && !agentPage.value && domain.value === value && psiModule.value === module && payoutOrder.value === order) return
  if (!canLeave()) return
  scope.abort()
  scope = new AbortController()
  missingPage.value = false
  agentPage.value = undefined
  if (agentOverPurchase.value) agentPanel.value = undefined
  domain.value = value
  psiModule.value = module
  payoutOrder.value = order
  if (source) {
    navigate(source, 'push')
    navigationRevision.value += 1
  }
  else updateUrl(true, 'push')
}

function openStockSource(href: string | undefined): void {
  if (href) chooseDomain('psi', 'purchase', '', new URL(href, location.origin))
}

function openAgentRecord(href: string): void {
  const url = new URL(href, location.origin)
  if (url.origin !== location.origin || url.searchParams.get('org') !== orgId.value) return
  if (url.pathname === '/purchasing/receipts') {
    if (purchasePage.value?.openSource(url.searchParams.get('order'), url.searchParams.get('receipt'))) return
    openStockSource(href)
  }
  else if (url.pathname === '/finance' && servicePaths.finance) {
    chooseDomain('finance', 'inventory', '', url)
  }
}

function dropAgentCredential(invalidated = false): Promise<void> {
  const credential = agentCredential.value
  agentCredential.value = undefined
  agentApi.value = undefined
  if (invalidated && credential) forgetAuthorization('agent', credential.grantId, credential.organization)
  return credential?.dispose() ?? Promise.resolve()
}

function clearAgent(): Promise<void> {
  agentScope.abort()
  agentScope = new AbortController()
  const discarded = dropAgentCredential()
  agentWorkspace.value = undefined
  agentPanel.value = undefined
  agentConversation.value = ''
  agentNotice.value = ''
  agentPending.value = false
  return discarded
}

watch(orgId, clearAgent, { flush: 'sync' })

function openAgentPage(page: AgentPage = 'conversation'): void {
  const previous = agentPage.value
  if (previous === page || !canLeave()) return
  agentPanel.value = undefined
  payoutOrder.value = ''
  missingPage.value = false
  agentPage.value = page
  updateUrl(!previous, 'push')
}

function openAgentPanel(question: { context: Context, label: string }, trigger: HTMLButtonElement): void {
  agentPanel.value = { ...question, trigger }
}

function closeAgentPanel(): void {
  const trigger = agentPanel.value?.trigger
  agentPanel.value = undefined
  void nextTick(() => {
    if (agentPanel.value) return
    const target = trigger?.isConnected ? trigger : document.querySelector<HTMLButtonElement>('.sidebar nav [aria-current="page"]')
    target?.focus({ preventScroll: true })
  })
}

async function allowAgent(resumeGrant?: string): Promise<void> {
  if (!orgId.value || agentPending.value) return
  const expected = Object.values(credentials.value).find(Boolean)
  if (!expected) return
  const organization = orgId.value
  agentPending.value = true
  agentNotice.value = ''
  const active = agentScope.signal
  try {
    const credential = await authorizeAgent(organization, expected, active, resumeGrant)
    active.throwIfAborted()
    const identity = Object.values(credentials.value).find(Boolean)
    if (credential.subject !== identity?.subject || credential.sessionId !== identity.sessionId) {
      await credential.dispose()
      agentNotice.value = '账号中心会话已切换，请重新登录。'
      return
    }
    agentWorkspace.value = { id: credential.organization, name: workspace.value?.name || credential.organization, domains: [] }
    agentCredential.value = credential
    rememberAuthorization('agent', credential, credential.organization)
    agentApi.value = new AgentApi(credential, active, () => {
      if (agentCredential.value !== credential) return
      void dropAgentCredential(true)
      agentNotice.value = '经营对话授权已失效，请重新授权。'
    })
  }
  catch (error) {
    if (active.aborted) return
    if (resumeGrant && error instanceof AuthorizationResumeRejected) {
      forgetAuthorization('agent', resumeGrant, organization)
      agentNotice.value = '原经营对话授权已失效，请重新授权。'
      return
    }
    if (error instanceof ApiError && error.code === 'DPOP_REPLAY_UNAVAILABLE') {
      agentNotice.value = agentError(error)
      return
    }
    agentNotice.value = resumeGrant ? '暂时无法恢复经营对话授权。请刷新重试或重新授权。'
      : error instanceof AgentKeyUnavailable
      || error instanceof AuthorizationWindowError
      ? error.message : '经营对话授权未完成，请重试。'
  }
  finally {
    if (!active.aborted) agentPending.value = false
  }
}

async function checkAgentExpiry(): Promise<void> {
  const credential = agentCredential.value
  if (!credential || credential.expiresAt > Date.now() + 45_000) return
  try { await credential.ensure(agentScope.signal) }
  catch (error) {
    if (error instanceof ApiError && error.code === 'DPOP_REPLAY_UNAVAILABLE') return
  }
  if (agentCredential.value === credential && credential.expiresAt <= Date.now()) {
    void dropAgentCredential(true)
    agentNotice.value = '经营对话授权已到期，请重新授权。'
  }
}

const agentExpiry = window.setInterval(() => { void checkAgentExpiry() }, 10_000)


function scheduleExpiry(): void {
  clearTimeout(expiry)
  const values = Object.values(credentials.value)
  if (!values.length) return
  const next = Math.min(...values.map(item => item.expiresAt - (item.canRenew?.() ? businessRenewalLead : 0)))
  expiry = setTimeout(async () => {
    const active = session.signal
    await Promise.all(authorizationDomains.map(async source => {
      const credential = credentials.value[source]
      if (!credential) return
      try { await credential.renew?.(active) }
      catch { /* The remaining lifetime is usable. An uncertain refresh is never replayed. */ }
      if (!active.aborted && credentials.value[source] === credential && credential.expiresAt <= Date.now()) {
        dropDomain(source, '会话已过期，请重新授权。')
      }
    }))
    if (!active.aborted) scheduleExpiry()
  }, Math.max(0, next - Date.now()))
}

function dropDomain(source: Domain, explanation: string, rejectedMutation = false): void {
  const draft = source === 'psi' ? (purchasePage.value?.draftStatus(rejectedMutation) ?? salesPage.value?.draftStatus(rejectedMutation)) : financePage.value?.draftStatus()
  const current = { ...credentials.value }
  if (current[source]) forgetAuthorization(source, current[source].grantId)
  delete current[source]
  credentials.value = current
  directories.value = { ...directories.value, [source]: undefined }
  if (source === 'finance' && domain.value === 'finance' && payoutOrder.value) {
    payoutOrder.value = ''
    updateUrl(false)
  }
  const outcome = draft === 'pending'
    ? '提交结果待确认。重新授权后，请先核对原单据或银行流水。'
    : draft === 'rejected' ? '本次提交已被拒绝，未保存新的变更。请重新登录后再办理。'
      : draft === 'editing' ? '未保存的录入已清除，重新授权后需要重新填写。' : ''
  failure.value = { ...failure.value, [source]: explanation }
  if (outcome) notice.value = outcome
}

async function read<T>(source: Domain, org: string | undefined, path: string, signal: AbortSignal,
  query?: Query, mutation?: Mutation, navigationScoped = true,
): Promise<T> {
  if (org && orgId.value !== org) throw new DOMException('Organization changed', 'AbortError')
  const credential = credentials.value[source]
  if (!credential) throw new ApiError(401)
  const scoped = AbortSignal.any(org && navigationScoped ? [session.signal, scope.signal, signal] : [session.signal, signal])
  try {
    await credential.renew?.(session.signal).catch(() => {})
    scoped.throwIfAborted()
    const token = credential.accessToken
    const value = await request<T>(source, credential, path, org, scoped, query, mutation).catch(async error => {
      if (!(error instanceof ApiError && error.status === 401)) throw error
      if (credentials.value[source] !== credential) throw error
      scoped.throwIfAborted()
      await credential.renew?.(session.signal, token).catch(() => {})
      scoped.throwIfAborted()
      if (credentials.value[source] !== credential || credential.accessToken === token) throw error
      scheduleExpiry()
      return request<T>(source, credential, path, org, scoped, query, mutation)
    })
    scoped.throwIfAborted()
    if (credentials.value[source] !== credential || (org && orgId.value !== org)) {
      throw new DOMException('Authorization changed', 'AbortError')
    }
    return value
  }
  catch (error) {
    if (error instanceof ApiError && error.status === 401 && credentials.value[source] === credential) {
      dropDomain(source, message(error), !!mutation)
    }
    throw error
  }
}

watch([() => workspace.value?.domains.includes('psi') ? orgId.value : '',
  () => credentials.value.psi, domain, psiModule, navigationRevision, psiAccessRefresh], ([org], _, onCleanup) => {
  if (psiAccess.value?.org_id !== org) psiAccess.value = undefined
  psiAccessPending.value = !!org
  psiAccessError.value = ''
  if (!org) return
  const request = new AbortController()
  onCleanup(() => request.abort())
  void read<Access>('psi', org, 'me/access', request.signal).then(access => {
    if (!request.signal.aborted) psiAccess.value = access
  }).catch(error => {
    if (!request.signal.aborted) {
      psiAccess.value = undefined
      psiAccessError.value = message(error)
    }
  }).finally(() => {
    if (!request.signal.aborted) psiAccessPending.value = false
  })
})

watch([orgId, () => credentials.value.finance, () => workspace.value?.domains.includes('finance'), financeAccessRefresh],
  ([org, credential, enabled], _, onCleanup) => {
    financePaymentAccess.value = false
    if (!credential || !enabled || financePermissions.value?.org_id !== org) financePermissions.value = undefined
    if (!org || !credential || !enabled) return
    const request = new AbortController()
    onCleanup(() => request.abort())
    void read<Access>('finance', org, 'me/access', request.signal).then(access => {
      if (!request.signal.aborted) {
        financePaymentAccess.value = access.capabilities.includes('settlement.create')
        financePermissions.value = access
      }
    }).catch(error => {
      if (!request.signal.aborted && error instanceof ApiError && [401, 403].includes(error.status)) financePermissions.value = undefined
    })
  }, { flush: 'sync', immediate: true })

watch(() => credentials.value.account, (credential, _, onCleanup) => {
  accountPermissions.value = undefined
  if (!credential) return
  const active = new AbortController()
  onCleanup(() => active.abort())
  void read<{ sub: string, capabilities: string[] }>('account', undefined, 'me/access', active.signal).then(value => {
    if (!active.signal.aborted) accountPermissions.value = { org_id: '', roles: [], field_access: {}, member_id: value.sub, capabilities: value.capabilities }
  }).catch(error => {
    if (!active.signal.aborted) failure.value = { ...failure.value, account: message(error) }
  })
})

async function openPurchasePayment(order: string): Promise<void> {
  if (!canOpenPurchasePayment.value || !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(order)) return
  const signal = scope.signal
  try {
    const access = await read<Access>('finance', orgId.value, 'me/access', signal)
    if (!access.capabilities.includes('settlement.create')) {
      financePaymentAccess.value = false
      return
    }
    const source = await read<{ id: string, coverage: string, status: string }>('psi', orgId.value, `purchase-orders/${order}`, signal)
    if (source.id !== order || source.coverage !== 'full' || !['confirmed', 'closed'].includes(source.status)) {
      notice.value = '请从可完整读取的已确认或已关闭采购单办理付款。'
      return
    }
    chooseDomain('finance', 'inventory', order)
  }
  catch (error) {
    if (!signal.aborted) {
      financePaymentAccess.value = false
      notice.value = message(error)
    }
  }
}

function refreshFinancePaymentAccess(): void {
  if (!document.hidden) financeAccessRefresh.value += 1
}

async function loadDirectory(source: Domain): Promise<void> {
  const signal = session.signal
  loadingDomains.value = [...loadingDomains.value, source]
  failure.value = { ...failure.value, [source]: undefined }
  try {
    const items = await allPages<Organization>((path, query) => read(source, undefined, path, signal, query), 'me/organizations')
    signal.throwIfAborted()
    directories.value = { ...directories.value, [source]: items }
    if (orgId.value) return
    const initial = source === 'finance'
      ? organizations.value.find(item => item.id === items[0]?.org_id)
      : organizations.value[0]
    if (!initial) return
    orgId.value = initial.id
    if (!initial.domains.includes(domain.value)) domain.value = initial.domains[0]
    updateUrl(false)
  }
  catch (error) {
    if (!signal.aborted) failure.value = { ...failure.value, [source]: message(error) }
  }
  finally {
    if (!signal.aborted) loadingDomains.value = loadingDomains.value.filter(item => item !== source)
  }
}

async function refreshDirectories(): Promise<void> {
  await Promise.all(availableDomains.filter(source => credentials.value[source]).map(loadDirectory))
}

async function login(source: Domain): Promise<void> {
  pending.value = true
  notice.value = ''
  const active = session.signal
  try {
    if (!signedIn.value) await signIn(source, false, active)
    else {
      const identity = Object.values(credentials.value).find(Boolean) || agentCredential.value
      const credential = await authorizeAdditional(source, active)
      active.throwIfAborted()
      if (identity?.subject !== credential.subject || identity.sessionId !== credential.sessionId) {
        await clearSession()
        notice.value = '账号中心会话已切换，请重新登录。'
        return
      }
      credentials.value = { ...credentials.value, [source]: credential }
      rememberAuthorization(source, credential)
      scheduleExpiry()
      if (source !== 'account') await loadDirectory(source)
    }
  }
  catch (error) {
    if (!active.aborted) notice.value = error instanceof AuthorizationWindowError
      ? error.message
      : '账号授权未完成，请重试。'
  }
  finally {
    pending.value = false
  }
}

function clearSession(): Promise<void> {
  session.abort()
  session = new AbortController()
  scope.abort()
  scope = new AbortController()
  clearTimeout(expiry)
  credentials.value = {}
  directories.value = {}
  failure.value = {}
  const storage = businessReceiptStorage()
  if (storage) clearBusinessReceipts(storage)
  const discarded = clearAgent()
  loadingDomains.value = []
  payoutOrder.value = ''
  orgId.value = ''
  forgetSession()
  return discarded
}

async function logout(): Promise<void> {
  if (logoutState.value === 'redirecting' || !canLeave()) return
  logoutState.value = 'redirecting'
  notice.value = ''
  const discarded = clearSession()
  seenLogout = recordLogout()
  broadcast?.postMessage('logout')
  try {
    const state = beginLogout()
    await discarded
    await signOut(state)
  }
  catch {
    logoutState.value = 'retry'
  }
}

function receiveLogout(generation?: string): void {
  if (generation === seenLogout) return
  if (generation) seenLogout = generation
  void clearSession()
  notice.value = '此浏览器中的工作台已退出。'
}

function storageChanged(event: StorageEvent): void {
  if (event.key === logoutGenerationKey && event.newValue && event.newValue === logoutGeneration()) receiveLogout(event.newValue)
}

function leave(event: PageTransitionEvent): void {
  if (event.persisted) {
    // The browser can freeze the old DOM before Vue flushes its updates.
    document.getElementById('app')?.setAttribute('hidden', '')
    session.abort()
    scope.abort()
  }
  void clearAgent()
}

function restorePage(event: PageTransitionEvent): void {
  if (event.persisted) location.reload()
}

async function restoreAuthorizations(
  saved: NonNullable<ReturnType<typeof rememberedAuthorizations>>, signal: AbortSignal,
): Promise<void> {
  const restored: Partial<Record<Domain, Credential>> = {}
  await Promise.all(authorizationDomains.map(async (source) => {
    const grant = saved.business[source]
    if (!grant) return
    try {
      const credential = await resumeBusiness(source, grant, saved, signal)
      signal.throwIfAborted()
      restored[source] = credential
      rememberAuthorization(source, credential)
    }
    catch (error) {
      if (signal.aborted) return
      if (error instanceof AuthorizationResumeRejected) {
        forgetAuthorization(source, grant)
        failure.value = { ...failure.value, [source]: '原授权已失效，请重新授权。' }
      }
      else failure.value = { ...failure.value, [source]: '暂时无法恢复授权。请刷新重试或重新授权。' }
    }
  }))
  signal.throwIfAborted()
  credentials.value = restored
  scheduleExpiry()
  await refreshDirectories()
  signal.throwIfAborted()
  const grant = workspace.value && saved.agent[orgId.value]
  if (grant && agentPath) await allowAgent(grant)
}

onMounted(async () => {
  wideAgentMedia.addEventListener('change', updateAgentLayout)
  window.addEventListener('popstate', restoreLocation)
  window.addEventListener('storage', storageChanged)
  window.addEventListener('pagehide', leave)
  window.addEventListener('pageshow', restorePage)
  document.addEventListener('visibilitychange', refreshFinancePaymentAccess)
  try {
    if (typeof BroadcastChannel === 'function') {
      broadcast = new BroadcastChannel('psi-workbench-session')
      broadcast.onmessage = event => {
        if (event.data === 'logout') receiveLogout()
      }
    }
  }
  catch { /* The storage event can deliver logout when the channel cannot be opened. */ }
  if (passwordSetup.value) { initialized.value = true; return }
  const callback = location.pathname === '/auth/callback'
  const active = session.signal
  try {
    if (handleLogoutCallback()) {
      notice.value = '已退出账号中心。'
      return
    }
    if (hasPendingLogout()) {
      logoutState.value = 'retry'
      return
    }
    const result = await handleCallback()
    active.throwIfAborted()
    acceptLocation()
    missingPage.value = !isWorkbenchPath(location.pathname)
    if (missingPage.value) return
    if (result) {
      rememberSession(result.domain)
      rememberAuthorization(result.domain, result.credential)
      credentials.value = { [result.domain]: result.credential }
      domain.value = result.domain
      orgId.value = new URLSearchParams(location.search).get('org') || ''
      agentPage.value = currentAgentPage()
      psiModule.value = currentPsiModule()
      payoutOrder.value = result.domain === 'finance' ? new URLSearchParams(location.search).get('payout_order') || '' : ''
      scheduleExpiry()
      if (result.domain !== 'account') await loadDirectory(result.domain)
    }
    else if (!callback) {
      const grants = rememberedAuthorizations()
      const remembered = grants ? null : rememberedDomain()
      if (grants) await restoreAuthorizations(grants, active)
      else if (remembered) {
        const requested = location.pathname === '/' || agentPage.value ? remembered : domain.value
        const source = servicePaths[requested] ? requested : availableDomains[0]
        if (source) await signIn(source, true, active)
      }
    }
  }
  catch {
    if (!active.aborted) {
      forgetSession()
      if (callback && location.pathname === accountAdminPath) domain.value = 'account'
      if (hasPendingLogout()) logoutState.value = 'retry'
      else notice.value = '登录或退出确认未完成，请重新登录。'
    }
  }
  finally {
    initialized.value = true
  }
})
onUnmounted(() => {
  wideAgentMedia.removeEventListener('change', updateAgentLayout)
  window.removeEventListener('popstate', restoreLocation)
  session.abort()
  clearTimeout(expiry)
  broadcast?.close()
  clearInterval(agentExpiry)
  window.removeEventListener('storage', storageChanged)
  window.removeEventListener('pagehide', leave)
  window.removeEventListener('pageshow', restorePage)
  document.removeEventListener('visibilitychange', refreshFinancePaymentAccess)
  void clearAgent()
})

function scopedReader(source: Domain, navigationScoped = true) {
  return computed(() => {
    const selected = source === 'account' ? undefined : orgId.value
    return <T>(path: string, signal: AbortSignal, query?: Query) => read<T>(source, selected, path, signal, query, undefined, navigationScoped)
  })
}
const readInventory = scopedReader('psi')
const readAgentCatalogue = scopedReader('psi', false)
const agentPanelProps = computed(() => {
  if (!agentPanel.value || !workspace.value) return
  return {
    api: agentApi.value,
    panelMode: agentPanelMode.value,
    organization: workspace.value.name,
    orgId: orgId.value,
    pending: agentPending.value,
    authorizationNotice: agentNotice.value,
    catalogue: workspace.value.domains.includes('psi') ? readAgentCatalogue.value : undefined,
    context: agentPanel.value.context,
    contextLabel: agentPanel.value.label,
    canOpenPurchasePayment: canOpenPurchasePayment.value,
  }
})
const readFinance = scopedReader('finance')
function scopedWriter(source: Domain) {
  return computed(() => {
    const selected = source === 'account' ? undefined : orgId.value
    return async <T>(path: string, key: string, body: string, signal: AbortSignal, method: 'POST' | 'PUT' = 'POST'): Promise<T> => {
      const credential = credentials.value[source]
      if (!credential) throw new ApiError(401)
      const active = session.signal
      const storage = businessReceiptStorage()
      const receipt = storage ? await claimBusinessReceipt(
        storage, [credential.subject, credential.sessionId, source, selected ?? '', method === 'POST' ? path : `PUT ${path}`], body, key,
      ).catch(() => undefined) : undefined
      if (active.aborted || signal.aborted || (selected !== undefined && orgId.value !== selected) || credentials.value[source] !== credential) {
        if (!receipt?.recovered) receipt?.settle()
        throw new DOMException('Authorization changed', 'AbortError')
      }
      try {
        const result = await read<T>(source, selected, path, signal, undefined, { key: receipt?.key ?? key, body, method })
        receipt?.settle()
        return result
      }
      catch (error) {
        if (!receipt?.recovered && error instanceof ApiError && [400, 403, 404, 409, 410, 422].includes(error.status)) {
          receipt?.settle()
        }
        throw error
      }
    }
  })
}
const writePurchase = scopedWriter('psi')
const writeFinance = scopedWriter('finance')
const readAccount = scopedReader('account')
const writeAccount = scopedWriter('account')
</script>

<template>
  <AccountPassword v-if="passwordSetup" :reset="resetPassword" />
  <template v-else>
  <a href="#main" class="skip">跳到内容</a>
  <div class="shell"  :class="{ 'signed-out': !signedIn }">
    <header class="topbar">
      <a href="/" class="brand" aria-label="PSI 进销存工作台"><span class="mark" aria-hidden="true" /> PSI 进销存</a>
      <div v-if="signedIn" class="context">
        <div v-if="domain !== 'account'" class="organization-picker">
          <label for="organization">当前企业</label>
          <select id="organization" aria-label="当前企业" :value="orgId" @change="selectOrg(($event.target as HTMLSelectElement).value)">
            <option value="" disabled>请选择企业</option>
            <option v-for="org in organizations" :key="org.id" :value="org.id">
              {{ org.name === org.id ? `未登记名称的企业 ${org.id}` : org.name }}（{{ org.domains.map(source => serviceNames[source]).join('、') || '经营对话' }}）
            </option>
          </select>
        </div>
        <span v-if="domain !== 'account'" class="topbar-divider" aria-hidden="true" />
        <button v-if="agentPath && workspace" type="button" class="agent-entry quiet" :aria-current="agentPage ? 'page' : undefined" @click="openAgentPage()">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" /></svg>
          <span>经营对话</span>
        </button>
        <span v-if="accountLabel" class="account-name" :title="accountLabel">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="8" r="4" /><path d="M4 20a8 8 0 0 1 16 0" /></svg>
          <span class="visually-hidden">当前登录账号 </span><bdi>{{ accountLabel }}</bdi>
        </span>
        <button type="button" class="account-logout quiet" @click="logout">退出登录</button>
      </div>
    </header>
    <aside class="sidebar" aria-label="模块">
      <nav v-if="signedIn" aria-label="业务模块">
        <button v-if="inventoryAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'inventory' ? 'page' : undefined" @click="chooseDomain('psi')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /><path d="m3.3 7 8.7 5 8.7-5M12 22V12" /></svg>
          <span>库存余额</span>
        </button>
        <button v-if="purchaseAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'purchase' ? 'page' : undefined" @click="chooseDomain('psi', 'purchase')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" /><path d="M14 2v6h6M9 15l2 2 4-4" /></svg>
          <span>采购收货</span>
        </button>
        <button v-if="salesAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'sales' ? 'page' : undefined" @click="chooseDomain('psi', 'sales')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 5h12v12H3zM15 9h4l2 4v4h-6M7 17a2 2 0 1 0 4 0M16 17a2 2 0 1 0 4 0" /></svg>
          <span>销售发货</span>
        </button>
        <button v-if="workspace?.domains.includes('finance')" type="button" :aria-current="!missingPage && !agentPage && domain === 'finance' && psiModule === 'inventory' ? 'page' : undefined" @click="chooseDomain('finance')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="2" y="5" width="20" height="14" rx="2" /><path d="M2 10h20" /></svg>
          <span>财务权限</span>
        </button>
        <button v-if="financeOperationsAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'finance' && psiModule === 'finance-operations' ? 'page' : undefined"
          @click="chooseDomain('finance', 'finance-operations')">财务办理</button>
        <button v-if="accountAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'account' ? 'page' : undefined"
          @click="chooseDomain('account')">账号管理</button>
        <button v-if="warehouseAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'warehouse' ? 'page' : undefined"
          @click="chooseDomain('psi', 'warehouse')">仓储作业</button>
        <button v-if="qualityAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'quality' ? 'page' : undefined"
          @click="chooseDomain('psi', 'quality')">质量管理</button>
        <button v-if="memberAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'members' ? 'page' : undefined"
          @click="chooseDomain('psi', 'members')">企业成员</button>
        <button v-if="financeMemberAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'finance' && psiModule === 'members' ? 'page' : undefined"
          @click="chooseDomain('finance', 'members')">财务成员</button>
      </nav>
      <div v-if="signedIn && availableDomains.some(item => !credentials[item])" class="connections">
        <button v-for="item in availableDomains.filter(value => !credentials[value])" :key="item" type="button" :disabled="pending" @click="login(item)">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4M10 17l5-5-5-5M15 12H3" /></svg>
          <span>授权{{ serviceNames[item] }}</span>
        </button>
      </div>
    </aside>
    <main id="main" class="sheet" tabindex="-1">
      <p v-if="notice && (signedIn || missingPage)" role="status" class="notice">{{ notice }}</p>
      <p v-for="item in authorizationDomains.filter(value => failure[value])" :key="item" role="status" class="notice">
        {{ serviceNames[item] }} · {{ failure[item] }}
        <button v-if="credentials[item] && item !== 'account'" type="button" @click="loadDirectory(item)">重试</button>
      </p>
      <div v-if="missingPage" class="welcome">
        <h1>页面不存在</h1>
        <p>请检查访问地址，或返回工作台首页。</p>
        <a href="/" class="primary">返回工作台</a>
      </div>
      <div v-else-if="!initialized || !signedIn" class="welcome">
        <div class="welcome-badge" aria-hidden="true">
          <svg class="welcome-icon" viewBox="0 0 24 24"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /><path d="m3.3 7 8.7 5 8.7-5M12 22V12" /></svg>
        </div>
        <h1>{{ domain === 'account' ? '账号管理' : availableDomains.includes('psi') ? '进销存工作台' : '财务工作台' }}</h1>
        <p v-if="logoutState === 'redirecting'" role="status" class="loading-bar">
          <span class="spinner" aria-hidden="true" />正在转到账号中心确认退出…
        </p>
        <p v-else-if="logoutState === 'retry'" role="status" class="notice welcome-notice">
          工作台已退出。账号中心退出仍需确认。
        </p>
        <p v-else>{{ initialized ? '登录后访问所属企业的库存、采购与财务业务。' : '正在检查登录会话…' }}</p>
        <p v-if="notice && !logoutState" role="status" class="notice welcome-notice">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9" /><path d="M12 8v5M12 16h.01" /></svg>
          <span>{{ notice }}</span>
        </p>
        <div v-if="logoutState === 'retry'" class="actions welcome-actions">
          <button type="button" class="primary welcome-cta welcome-cta-wide" @click="logout">重试统一退出</button>
        </div>
        <div v-else-if="initialized && !logoutState" class="actions welcome-actions">
          <button v-for="(item, index) in visibleLoginDomains" :key="item" type="button" :disabled="pending"
            class="welcome-cta" :class="{ primary: index === 0 }" @click="login(item)">
            <svg v-if="item === 'psi'" class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /><path d="m3.3 7 8.7 5 8.7-5M12 22V12" /></svg>
            <svg v-else class="icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="2" y="5" width="20" height="14" rx="2" /><path d="M2 10h20" /></svg>
            <span>登录{{ serviceNames[item] }}</span>
          </button>
        </div>
        <p v-else-if="!initialized && !logoutState" class="loading-bar"><span class="spinner" aria-hidden="true" />请稍候</p>
        <p class="welcome-foot">经由统一账号中心认证 · 仅读取当前授权企业</p>
      </div>
      <template v-else-if="domain === 'account' && !agentPage">
        <OperationsPanel v-if="accountPermissions && accountAccess" ref="operationsPage"
          :resources="accountResources" title="账号管理" :access="accountPermissions" :read="readAccount" :write="writeAccount" />
        <div v-else class="welcome">
          <h1>账号管理</h1>
          <p v-if="credentials.account">{{ accountPermissions ? '当前账号没有查看账号目录的权限。' : '正在核对账号管理权限。' }}</p>
          <button v-else-if="servicePaths.account" type="button" :disabled="pending" @click="login('account')">授权账号管理</button>
        </div>
      </template>
      <template v-else>
        <p v-if="loadingDomains.length" role="status" class="loading-bar"><span class="spinner" aria-hidden="true" />正在加载所属企业…</p>
        <div class="work-area" :class="{ 'work-area-with-agent': agentPanel && workspace && wideAgent && !agentOverPurchase }">
          <div v-show="!agentPanel || !workspace || agentPanelMode !== 'page'" class="work-area-content">
            <KeepAlive :key="orgId">
              <AgentView v-if="agentPage && agentPath && workspace" :api="agentApi"
                :preferences-page="agentPage === 'preferences'" :navigation-revision="navigationRevision"
                :organization="workspace.name" :org-id="orgId" :pending="agentPending" :authorization-notice="agentNotice"
                :catalogue="workspace.domains.includes('psi') ? readAgentCatalogue : undefined" :can-open-purchase-payment="canOpenPurchasePayment"
                @authorize="allowAgent" @open-record="openAgentRecord" @open-purchase-payment="openPurchasePayment"
                @conversation-changed="agentConversation = $event"
                @show-preferences="openAgentPage('preferences')" @show-conversation="openAgentPage()" />
            </KeepAlive>
            <div v-if="agentPage && !agentPath" class="welcome">
              <h1>经营对话不可用</h1>
              <p>当前工作台未启用经营对话。</p>
            </div>
            <template v-else-if="!agentPage || !workspace">
              <OperationsPanel v-if="domain === 'finance' && psiModule === 'finance-operations' && financePermissions && financeOperationsAccess"
                :key="`finance:${orgId}:${navigationRevision}`" ref="operationsPage"
                :resources="financeResources" title="财务办理" :access="financePermissions" :read="readFinance" :write="writeFinance" />
              <OperationsPanel v-else-if="domain === 'psi'  && psiAccess && ((psiModule === 'warehouse' && warehouseAccess) || (psiModule === 'quality' && qualityAccess))"
                :key="`${psiModule}:${orgId}:${navigationRevision}`" ref="operationsPage"
                :resources="psiModule === 'warehouse' ? warehouseResources : qualityResources" :title="psiModule === 'warehouse' ? '仓储作业' : '质量管理'"
                :access="psiAccess" :read="readInventory" :write="writePurchase" />
              <MemberOperations v-else-if="psiModule === 'members' && domain !== 'account' && (domain === 'psi' ? memberAccess : financeMemberAccess)"
                :key="`${domain}:${orgId}:${navigationRevision}`" ref="memberPage" :domain="domain"
                :read="domain === 'psi' ? readInventory : readFinance" :write="domain === 'psi' ? writePurchase : writeFinance" />
              <PurchaseReceipts v-else-if="purchaseAccess && domain === 'psi' && psiModule === 'purchase'"
                :key="`${orgId}:${navigationRevision}`" ref="purchasePage" :read="readInventory" :write="writePurchase"
                :organization-name="workspace?.name" :agent-enabled="!!agentPath" :assistant-open="agentOverPurchase"
                @ask="openAgentPanel" @close-assistant="closeAgentPanel">
                <template #assistant>
                  <AgentView v-if="agentOverPurchase && agentPanelProps" :key="orgId" v-bind="agentPanelProps"
                    @authorize="allowAgent" @close="closeAgentPanel" @open-record="openAgentRecord"
                    @open-purchase-payment="openPurchasePayment" />
                </template>
              </PurchaseReceipts>
              <SalesFulfillment v-else-if="salesAccess && domain === 'psi' && psiModule === 'sales'"
                :key="`${orgId}:${navigationRevision}`" ref="salesPage" :read="readInventory" :write="writePurchase" />
              <InventoryView v-else-if="inventoryAccess && domain === 'psi' && psiModule === 'inventory'" :key="`${orgId}:${navigationRevision}`" :read="readInventory"
                :agent-enabled="!!agentPath" @ask="openAgentPanel" @open-source="openStockSource" />
              <div v-else-if="workspace?.domains.includes('psi') && domain === 'psi'" class="welcome">
                <h1>进销存权限</h1>
                <p v-if="psiAccessPending" role="status">正在核对当前企业的进销存权限…</p>
                <p v-else-if="psiAccessError" role="status">{{ psiAccessError }}</p>
                <p v-else-if="inventoryAccess || purchaseAccess || salesAccess || warehouseAccess || qualityAccess || memberAccess">当前岗位无法打开此模块。请从业务模块选择可用入口。</p>
                <p v-else>当前账号没有可在工作台使用的进销存模块。请联系企业管理员核对岗位与权限。</p>
                <button v-if="!psiAccessPending" type="button" @click="psiAccessRefresh++">刷新进销存权限</button>
              </div>
              <FinanceAccess ref="financePage" v-else-if="workspace?.domains.includes('finance') && domain === 'finance' && psiModule === 'inventory'" :key="`${orgId}:${navigationRevision}`" :read="readFinance"
                :write="writeFinance" :payout-order="payoutOrder" :read-order="workspace.domains.includes('psi') ? readInventory : undefined"
                :agent-enabled="!!agentPath" @ask="openAgentPanel" @open-source="openStockSource" />
              <div v-else-if="workspace && domain !== 'account' && availableDomains.includes(domain) && !credentials[domain]" class="welcome">
                <h1>{{ failure[domain] ? '请重新授权' : '请授权' }}{{ serviceNames[domain] }}</h1>
                <p>当前企业为{{ workspace.name }}。授权后可继续访问{{ serviceNames[domain] }}。</p>
                <button type="button" :disabled="pending" @click="login(domain)">{{ failure[domain] ? '重新授权' : '授权' }}{{ serviceNames[domain] }}</button>
              </div>
              <div v-else-if="psiModule === 'members' && workspace" class="welcome">
                <h1>成员管理</h1><p>当前岗位没有成员管理权限。</p>
              </div>
              <div v-else-if="!loadingDomains.length" class="welcome">
                <h1>{{ organizations.length ? '选择企业' : '尚无可用企业' }}</h1>
                <p v-if="organizations.length">请从当前账号已授权的企业中选择。</p>
                <p v-else>请联系企业管理员开通企业访问权限。开通后，刷新所属企业即可继续。</p>
                <button v-if="!organizations.length" type="button" @click="refreshDirectories">刷新所属企业</button>
              </div>
            </template>
          </div>
          <AgentView v-if="!agentOverPurchase && agentPanelProps" :key="orgId" v-bind="agentPanelProps"
            @authorize="allowAgent" @close="closeAgentPanel" @open-record="openAgentRecord"
            @open-purchase-payment="openPurchasePayment" />
        </div>
      </template>
    </main>
  </div>
  </template>
</template>
