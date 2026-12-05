<script setup lang="ts">
import type { Mutation, Query } from './api'
import type { AgentCredential, Context } from './agent-api'
import type { Access, Credential, Domain, Organization, Workspace } from './types'
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message, request } from './api'
import { isAdminDenied } from './admin-directory'
import { AgentApi, agentError } from './agent-api'
import { AgentKeyUnavailable } from './agent-keys'
import { businessReceiptStorage, claimBusinessReceipt, clearBusinessReceipts } from './business-receipts'
import { businessRenewalLead } from './business-refresh'
import { AuthorizationResumeRejected, AuthorizationWindowError, authorizeAdditional, authorizeAgent, beginLogout, forgetAuthorization, forgetPageSession, forgetRememberedAuthorizations, handleCallback, handleLogoutCallback, hasPendingLogout, isAuthorizationDenied, logoutGeneration, logoutGenerationKey, recordLogout, rememberedAuthorizations, rememberedDomain, rememberAuthorization, rememberSession, resumeBusiness, signIn, signOut } from './auth'
import { uuid } from './authorization-memory'
import { agentPath, agentPreferencesPath, issuers, serviceNames, servicePaths } from './config'
import { resumeByNavigation } from './auth'
import { catalogResources } from './catalog-operations'
import { acceptLocation, clearScopedFilters, isWorkbenchPath, locationChanged, navigate, restoreAcceptedLocation } from './navigation'
import AgentView from './AgentView.vue'
import AccountPassword from './AccountPassword.vue'
import AccountOperations from './AccountOperations.vue'
import OrganizationOperations from './OrganizationOperations.vue'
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
function locationOrganization(): string {
  const id = new URLSearchParams(location.search).get('org') ?? ''
  return uuid.test(id) ? id.toLowerCase() : ''
}
const orgId = ref(locationOrganization())
const accessPath = '/access'
const accountAdminPath = '/access/accounts'
const organizationAdminPath = '/access/organizations'
const isAccountAdminPath = (path: string) => path === accountAdminPath || path === organizationAdminPath
const organizationAdminPage = ref(location.pathname === organizationAdminPath)
const inventoryMemberPath = '/access/inventory-members'
const financeMemberPath = '/access/finance-members'
const accessLanding = ref(location.pathname === accessPath)
const adminNavOpen = ref(false)
const passwordSetup = ref(location.pathname === '/activation' || location.pathname === '/password/reset')
const resetPassword = ref(location.pathname === '/password/reset')
const domain = ref<Domain>(isAccountAdminPath(location.pathname) ? 'account'
  : location.pathname === inventoryMemberPath ? 'psi'
    : (location.pathname.startsWith('/finance') || location.pathname === financeMemberPath) ? 'finance' : availableDomains[0] ?? 'psi')
const locationIsAccountDirectory = computed(() => inAccess.value && !accessLanding.value && domain.value === 'account' && !organizationAdminPage.value)
const visibleLoginDomains = computed<Domain[]>(() => {
  if (accessLanding.value) return availableDomains
  if (inAccess.value) return servicePaths[domain.value] ? [domain.value] : []
  return availableDomains
})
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
type PsiModule = 'inventory' | 'purchase' | 'sales' | 'members' | 'warehouse' | 'quality' | 'catalog' | 'finance-operations'
const psiPaths: Record<PsiModule, string> = { inventory: '/warehouse/inventory', purchase: '/purchasing/receipts', sales: '/sales', members: inventoryMemberPath, warehouse: '/warehouse', quality: '/quality', catalog: '/catalog', 'finance-operations': '/finance/operations' }
function currentPsiModule(): PsiModule {
  if (location.pathname === psiPaths.purchase) return 'purchase'
  if (location.pathname === psiPaths.sales) return 'sales'
  if (location.pathname === psiPaths.warehouse) return 'warehouse'
  if (location.pathname === psiPaths.quality) return 'quality'
  if (location.pathname === psiPaths.catalog) return 'catalog'
  if (location.pathname === psiPaths['finance-operations']) return 'finance-operations'
  if ([psiPaths.members, financeMemberPath].includes(location.pathname)) return 'members'
  return 'inventory'
}
const psiModule = ref(currentPsiModule())
const inAccess = computed(() => !missingPage.value && !agentPage.value && (
  accessLanding.value || domain.value === 'account' || psiModule.value === 'members'
))
const accessHeading = computed(() => accessLanding.value ? '管理员后台' : domain.value === 'account' ? (organizationAdminPage.value ? '超级管理员后台' : '账号运维后台') : '企业管理员后台')
const payoutOrder = ref(location.pathname === '/finance' ? new URLSearchParams(location.search).get('payout_order') || '' : '')
const purchasePage = ref<InstanceType<typeof PurchaseReceipts>>()
const financePage = ref<InstanceType<typeof FinanceAccess>>()
const operationsPage = ref<InstanceType<typeof OperationsPanel>>()
const memberPage = ref<InstanceType<typeof MemberOperations>>()
const accountPage = ref<InstanceType<typeof AccountOperations>>()
const organizationPage = ref<InstanceType<typeof OrganizationOperations>>()
const salesPage = ref<InstanceType<typeof SalesFulfillment>>()

function canLeave(): boolean {
  return (purchasePage.value?.canLeave() ?? true) && (financePage.value?.canLeave() ?? true) && (salesPage.value?.canLeave() ?? true) && (memberPage.value?.canLeave() ?? true) && (accountPage.value?.canLeave() ?? true) && (organizationPage.value?.canLeave() ?? true) && (operationsPage.value?.canLeave() ?? true)
}
const notice = ref('')
const adminAuthorizationDenied = ref(false)
const adminAuthorizationDeniedMessage = '当前账号的管理员授权未通过。请切换到有权限的账号，或返回工作台。'
const canReturnToWorkbench = computed(() => inAccess.value && availableDomains.length > 0)
const returnToWorkbenchPrimary = computed(() => canReturnToWorkbench.value && adminAuthorizationDenied.value)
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
const navigationAccess = shallowRef<Promise<Access>>()
const psiAccessPending = ref(false)
const psiAccessError = ref('')
const psiAccessRefresh = ref(0)
const inventoryAccess = computed(() => !!psiAccess.value?.capabilities.includes('inventory.read'))
const purchaseAccess = computed(() => !!psiAccess.value?.capabilities.includes('purchase.read'))
const salesAccess = computed(() => !!psiAccess.value?.capabilities.includes('sales.read'))
const warehouseAccess = computed(() => warehouseResources.some(section => psiAccess.value?.capabilities.includes(section.capability)))
const qualityAccess = computed(() => !!psiAccess.value?.capabilities.includes('inspection.read'))
const catalogAccess = computed(() => !!psiAccess.value?.capabilities.includes('catalog.manage'))
const operationsModule = computed(() => {
  if (psiModule.value === 'warehouse' && warehouseAccess.value) return { title: '仓储作业', resources: warehouseResources }
  if (psiModule.value === 'quality' && qualityAccess.value) return { title: '质量管理', resources: qualityResources }
  if (psiModule.value === 'catalog' && catalogAccess.value) return { title: '商品、往来单位与仓库档案', resources: catalogResources }
})
const memberAccess = computed(() => !!psiAccess.value?.capabilities.some(item => item === 'member.read' || item === 'member.manage'))
const accountPermissions = shallowRef<{ sub: string, capabilities: string[] }>()
const accountAccessPending = ref(false)
const accountAccessError = ref('')
const accountAccessRefresh = ref(0)
const financeAccessPending = ref(false)
const financeAccessError = ref('')
const financePermissions = shallowRef<Access>()
const accountDirectoryAccess = computed(() => !!accountPermissions.value?.capabilities.some(item => item === 'account.directory.read' || item === 'account.create'))
const organizationAccess = computed(() => !!accountPermissions.value?.capabilities.includes('organization.admin'))
const platformOnly = computed(() => organizationAccess.value || domain.value === 'account' && organizationAdminPage.value)
watch(organizationAccess, allowed => {
  if (allowed && !organizationAdminPage.value && !passwordSetup.value) openAccountAdmin(organizationAdminPath)
})
const accountAccess = computed(() => accountDirectoryAccess.value || organizationAccess.value)
const financeMemberAccess = computed(() => !!financePermissions.value?.capabilities.includes('member.directory.read'))
const financeOperationsAccess = computed(() => financeResources.some(section => financePermissions.value?.capabilities.includes(section.capability)))
const financePaymentAccess = ref(false)
const canOpenPurchasePayment = computed(() => financePaymentAccess.value && workspace.value?.domains.includes('psi'))
const financeAccessRefresh = ref(0)

const enterpriseAdminLinks = computed(() => [
  ...(memberAccess.value ? [{ path: inventoryMemberPath, domain: 'psi' as const, label: '进销存成员' }] : []),
  ...(financeMemberAccess.value ? [{ path: financeMemberPath, domain: 'finance' as const, label: '财务岗位' }] : []),
])
const accessPending = computed(() => accountAccessPending.value || psiAccessPending.value || financeAccessPending.value || !!loadingDomains.value.length)

function recheckEnterpriseAdmin() {
  if (domain.value === 'psi') {
    psiAccess.value = undefined
    psiAccessRefresh.value++
  }
  else {
    financePermissions.value = undefined
    financeAccessRefresh.value++
  }
}

function enterpriseAdminHref(path: string): string {
  const url = new URL(path, location.origin)
  if (orgId.value) url.searchParams.set('org', orgId.value)
  return url.pathname + url.search
}

watch([accessLanding, initialized, accessPending, accountAccess, enterpriseAdminLinks], () => {
  if (!inAccess.value || !accessLanding.value || !initialized.value || accessPending.value) return
  const source = accountAccess.value ? 'account' : enterpriseAdminLinks.value[0]?.domain
  if (!source) return
  accessLanding.value = false
  organizationAdminPage.value = source === 'account' && !!organizationAccess.value && !accountDirectoryAccess.value
  domain.value = source
  psiModule.value = 'members'
  updateUrl(false)
})

function updateUrl(clearFilters = true, mode: 'push' | 'replace' = 'replace'): void {
  const url = new URL(location.href)
  url.pathname = agentPage.value === 'preferences' ? agentPreferencesPath
    : agentPage.value === 'conversation' ? '/agent'
    : accessLanding.value ? accessPath
    : domain.value === 'account' ? (organizationAdminPage.value ? organizationAdminPath : accountAdminPath)
    : domain.value === 'finance' ? (psiModule.value === 'members' ? financeMemberPath
      : psiModule.value === 'finance-operations' ? psiPaths['finance-operations'] : '/finance')
      : psiPaths[psiModule.value]
  if (orgId.value && (domain.value !== 'account' || accessLanding.value)) url.searchParams.set('org', orgId.value)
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
  adminNavOpen.value = false
  const nextAgentPage = currentAgentPage()
  if (!agentPage.value || !nextAgentPage) {
    scope.abort()
    scope = new AbortController()
  }
  const url = new URL(location.href)
  passwordSetup.value = url.pathname === '/activation' || url.pathname === '/password/reset'
  resetPassword.value = url.pathname === '/password/reset'
  if (nextAgentPage || !isWorkbenchPath(url.pathname) || agentOverPurchase.value) agentPanel.value = undefined
  if (!isAccountAdminPath(url.pathname) && url.searchParams.get('org') !== (orgId.value || null)) {
    clearScopedFilters(url)
    if (orgId.value) url.searchParams.set('org', orgId.value)
    else url.searchParams.delete('org')
    navigate(url)
  }
  missingPage.value = !isWorkbenchPath(url.pathname)
  accessLanding.value = url.pathname === accessPath
  organizationAdminPage.value = url.pathname === organizationAdminPath
  agentPage.value = nextAgentPage
  psiModule.value = currentPsiModule()
  if (isAccountAdminPath(url.pathname)) domain.value = 'account'
  else if (url.pathname === '/finance' || url.pathname === financeMemberPath || url.pathname === psiPaths['finance-operations']) domain.value = 'finance'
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
  if (!inAccess.value && entry?.domains.length && !entry.domains.includes(domain.value)) domain.value = entry.domains[0]
  missingPage.value = false
  updateUrl()
}

function chooseDomain(value: Domain, module: PsiModule = 'inventory', order = '', source?: URL): void {
  if (!source && !accessLanding.value && !missingPage.value && !agentPage.value && domain.value === value && psiModule.value === module && payoutOrder.value === order) return
  if (!canLeave()) return
  adminNavOpen.value = false
  scope.abort()
  scope = new AbortController()
  missingPage.value = false
  accessLanding.value = false
  agentPage.value = undefined
  if (agentOverPurchase.value) agentPanel.value = undefined
  domain.value = value
  psiModule.value = module
  payoutOrder.value = order
  if (source) {
    organizationAdminPage.value = source.pathname === organizationAdminPath
    navigate(source, 'push')
    navigationRevision.value += 1
  }
  else updateUrl(true, 'push')
}

function openAccountAdmin(path: string) {
  if (location.pathname !== path) chooseDomain('account', 'members', '', new URL(path, location.origin))
}

function openEnterpriseAdmin() {
  if (inAccess.value && !accessLanding.value && domain.value !== 'account') return
  const target = enterpriseAdminLinks.value[0]
  if (target) chooseDomain(target.domain, 'members')
}

function openStockSource(href: string | undefined): void {
  if (!href) return
  const target = new URL(href, location.origin)
  if (target.origin === location.origin) chooseDomain('psi', 'purchase', '', target)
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
    void dropAgentCredential()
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
  query?: Query, mutation?: Mutation, navigationScoped = true, gateway: Domain = source,
): Promise<T> {
  if (org && orgId.value !== org) throw new DOMException('Organization changed', 'AbortError')
  const credential = credentials.value[source]
  if (!credential) throw new ApiError(401)
  const scoped = AbortSignal.any(org && navigationScoped ? [session.signal, scope.signal, signal] : [session.signal, signal])
  try {
    await credential.renew?.(session.signal).catch(() => {})
    scoped.throwIfAborted()
    const token = credential.accessToken
    const value = await request<T>(source, credential, path, org, scoped, query, mutation, gateway).catch(async error => {
      if (!(error instanceof ApiError && error.status === 401)) throw error
      if (credentials.value[source] !== credential) throw error
      scoped.throwIfAborted()
      await credential.renew?.(session.signal, token).catch(() => {})
      scoped.throwIfAborted()
      if (credentials.value[source] !== credential || credential.accessToken === token) throw error
      scheduleExpiry()
      return request<T>(source, credential, path, org, scoped, query, mutation, gateway)
    })
    scoped.throwIfAborted()
    if (credentials.value[source] !== credential || (org && orgId.value !== org)) {
      throw new DOMException('Authorization changed', 'AbortError')
    }
    return value
  }
  catch (error) {
    if (error instanceof ApiError && error.status === 401 && credentials.value[source] === credential) {
      if (credential.expiresAt > Date.now()) forgetAuthorization(source, credential.grantId)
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
  navigationAccess.value = undefined
  if (!org) return
  const request = new AbortController()
  onCleanup(() => request.abort())
  const accessRequest = read<Access>('psi', org, 'me/access', request.signal)
  navigationAccess.value = accessRequest
  void accessRequest.then(access => {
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
    financeAccessPending.value = false
    financeAccessError.value = ''
    if (!credential || !enabled || financePermissions.value?.org_id !== org) financePermissions.value = undefined
    if (!org || !credential || !enabled) return
    financeAccessPending.value = true
    const request = new AbortController()
    onCleanup(() => request.abort())
    void read<Access>('finance', org, 'me/access', request.signal, undefined, undefined, false).then(access => {
      if (!request.signal.aborted) {
        financePaymentAccess.value = access.capabilities.includes('settlement.create')
        financePermissions.value = access
      }
    }).catch(error => {
      if (!request.signal.aborted) {
        if (isAdminDenied(error)) financePermissions.value = undefined
        financeAccessError.value = message(error)
      }
    }).finally(() => {
      if (!request.signal.aborted) financeAccessPending.value = false
    })
  }, { flush: 'sync', immediate: true })

watch([() => credentials.value.account, accountAccessRefresh], ([credential], _, onCleanup) => {
  accountPermissions.value = undefined
  accountAccessError.value = ''
  accountAccessPending.value = !!credential
  if (!credential) return
  const active = new AbortController()
  onCleanup(() => active.abort())
  void read<{ sub: string, capabilities: string[] }>('account', undefined, 'me/access', active.signal).then(value => {
    if (!active.signal.aborted) accountPermissions.value = value
  }).catch(error => {
    if (!active.signal.aborted) accountAccessError.value = error instanceof ApiError && error.status === 403
      ? '当前账号没有超级管理员权限。' : message(error)
  }).finally(() => {
    if (!active.signal.aborted) accountAccessPending.value = false
  })
}, { flush: 'sync' })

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
    if (!inAccess.value && !initial.domains.includes(domain.value)) domain.value = initial.domains[0]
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

async function login(source: Domain, prompt: 'consent' | 'login' = 'consent'): Promise<void> {
  if (prompt === 'login' && !canLeave()) return
  pending.value = true
  adminAuthorizationDenied.value = false
  notice.value = ''
  const active = session.signal
  try {
    if (!signedIn.value || prompt === 'login') await signIn(source, prompt, active)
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
    if (!active.aborted) {
      adminAuthorizationDenied.value = source === 'account' && isAuthorizationDenied(error)
      notice.value = adminAuthorizationDenied.value ? adminAuthorizationDeniedMessage
        : error instanceof AuthorizationWindowError ? error.message : '账号授权未完成，请重试。'
    }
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
  forgetPageSession()
  return discarded
}

async function logout(): Promise<void> {
  if (logoutState.value === 'redirecting' || !canLeave()) return
  logoutState.value = 'redirecting'
  notice.value = ''
  seenLogout = recordLogout()
  const discarded = clearSession()
  forgetRememberedAuthorizations()
  broadcast?.postMessage({ logout: seenLogout })
  try {
    const state = beginLogout()
    await discarded
    await signOut(state)
  }
  catch {
    logoutState.value = 'retry'
  }
}

function receiveLogout(generation: string): void {
  const latest = logoutGeneration()
  if (generation === seenLogout || (latest && generation !== latest)) return
  seenLogout = generation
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
        if (typeof event.data?.logout === 'string') receiveLogout(event.data.logout)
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
    accessLanding.value = location.pathname === accessPath
    organizationAdminPage.value = location.pathname === organizationAdminPath
    if (missingPage.value) return
    if (result) {
      if ('accountDenied' in result) {
        if (isAccountAdminPath(location.pathname)) domain.value = 'account'
        adminAuthorizationDenied.value = true
        notice.value = adminAuthorizationDeniedMessage
        return
      }
      rememberSession(result.domain)
      rememberAuthorization(result.domain, result.credential)
      credentials.value = { [result.domain]: result.credential }
      domain.value = result.domain
      orgId.value = locationOrganization()
      agentPage.value = currentAgentPage()
      psiModule.value = currentPsiModule()
      payoutOrder.value = result.domain === 'finance' ? new URLSearchParams(location.search).get('payout_order') || '' : ''
      scheduleExpiry()
      if (result.domain !== 'account') await loadDirectory(result.domain)
    }
    else if (!callback) {
      const grants = rememberedAuthorizations()
      const remembered = grants ? null : rememberedDomain()
      if (grants) {
        if (location.origin !== issuers.account) {
          const fallback = location.pathname === '/' || accessLanding.value || agentPage.value
          const source = grants.business[domain.value] ? domain.value
            : fallback ? authorizationDomains.find(item => grants.business[item]) : undefined
          const grant = source && grants.business[source]
          if (source && grant) await resumeByNavigation(source, grant, grants, active)
        } else {
          await restoreAuthorizations(grants, active)
        }
      }
      else if (remembered) {
        const requested = location.pathname === '/' || accessLanding.value || agentPage.value ? remembered : domain.value
        const source = servicePaths[requested] ? requested : availableDomains[0]
        if (source) await signIn(source, 'none', active)
      }
    }
  }
  catch {
    if (!active.aborted) {
      forgetPageSession()
      if (callback && isAccountAdminPath(location.pathname)) {
        domain.value = 'account'
        organizationAdminPage.value = location.pathname === organizationAdminPath
      }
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

function scopedReader(source: Domain, navigationScoped = true, gateway: Domain = source) {
  return computed(() => {
    const selected = source === 'account' ? undefined : orgId.value
    return <T>(path: string, signal: AbortSignal, query?: Query) => read<T>(source, selected, path, signal, query, undefined, navigationScoped, gateway)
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
function scopedWriter(source: Domain, gateway: Domain = source) {
  return computed(() => {
    const selected = source === 'account' ? undefined : orgId.value
    return async <T>(path: string, key: string, body: string, signal: AbortSignal, method: 'POST' | 'PUT' = 'POST'): Promise<T> => {
      const credential = credentials.value[source]
      if (!credential) throw new ApiError(401)
      const active = session.signal
      const storage = businessReceiptStorage()
      const receipt = storage ? await claimBusinessReceipt(
        storage, [credential.subject, credential.sessionId, source, ...(gateway === source ? [] : [gateway]), selected ?? '', method === 'POST' ? path : `PUT ${path}`], body, key,
      ).catch(() => undefined) : undefined
      if (active.aborted || signal.aborted || (selected !== undefined && orgId.value !== selected) || credentials.value[source] !== credential) {
        if (!receipt?.recovered) receipt?.settle()
        throw new DOMException('Authorization changed', 'AbortError')
      }
      try {
        const result = await read<T>(source, selected, path, signal, undefined, { key: receipt?.key ?? key, body, method }, true, gateway)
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
const readOrganizations = scopedReader('account', true, 'psi')
const writeOrganizations = scopedWriter('account', 'psi')
</script>

<template>
  <AccountPassword v-if="passwordSetup" :reset="resetPassword" />
  <template v-else>
  <a href="#main" class="skip">跳到内容</a>
  <div class="shell" :class="{ 'signed-out': !signedIn, 'admin-shell': inAccess && signedIn, 'admin-sign-in': inAccess && !signedIn }">
    <header class="topbar">
      <a :href="platformOnly ? organizationAdminPath : '/'" class="brand" aria-label="PSI 进销存工作台"><span class="mark" aria-hidden="true" /> PSI 进销存</a>
      <div v-if="signedIn" class="context">
        <div v-if="!platformOnly && (domain !== 'account' || accessLanding)" class="organization-picker">
          <label for="organization">当前企业</label>
          <select id="organization" aria-label="当前企业" :value="orgId" @change="selectOrg(($event.target as HTMLSelectElement).value)">
            <option value="" disabled>请选择企业</option>
            <option v-for="org in organizations" :key="org.id" :value="org.id">
              {{ org.name === org.id ? `未登记名称的企业 ${org.id}` : org.name }}（{{ org.domains.map(source => serviceNames[source]).join('、') || '经营对话' }}）
            </option>
          </select>
        </div>
        <span v-if="!platformOnly && (domain !== 'account' || accessLanding)" class="topbar-divider" aria-hidden="true" />
        <button v-if="!platformOnly && agentPath && workspace" type="button" class="agent-entry quiet" :aria-current="agentPage ? 'page' : undefined" @click="openAgentPage()">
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
      <button v-if="signedIn && inAccess" type="button" class="admin-nav-toggle"
        :aria-expanded="adminNavOpen" aria-controls="workbench-modules" @click="adminNavOpen = !adminNavOpen">
        <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h16" /></svg>
        工作台模块
      </button>
      <nav v-if="signedIn" id="workbench-modules" :class="{ 'admin-nav-open': adminNavOpen }" aria-label="业务模块">
        <template v-if="!platformOnly">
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
          @click="chooseDomain('finance', 'finance-operations')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M6 3h12v18l-3-2-3 2-3-2-3 2Z" /><path d="M9 8h6M9 12h6M9 16h4" /></svg>
          <span>财务办理</span>
        </button>

        <button v-if="warehouseAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'warehouse' ? 'page' : undefined"
          @click="chooseDomain('psi', 'warehouse')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 9.5 12 4l9 5.5V20a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V9.5Z" /><path d="M7 21v-8h10v8M7 17h10" /></svg>
          <span>仓储作业</span>
        </button>
        <button v-if="catalogAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'catalog' ? 'page' : undefined"
          @click="chooseDomain('psi', 'catalog')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H19a1 1 0 0 1 1 1v18a1 1 0 0 1-1 1H6.5a1 1 0 0 1 0-5H20" /></svg>
          <span>档案管理</span>
        </button>
        <button v-if="qualityAccess" type="button" :aria-current="!missingPage && !agentPage && domain === 'psi' && psiModule === 'quality' ? 'page' : undefined"
          @click="chooseDomain('psi', 'quality')">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="8" y="2" width="8" height="4" rx="1" /><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2" /><path d="m9 14 2 2 4-4" /></svg>
          <span>质量管理</span>
        </button>

        <button v-if="enterpriseAdminLinks.length || inAccess && !accessLanding && domain !== 'account'" type="button"
          :aria-current="inAccess && !accessLanding && domain !== 'account' ? 'page' : undefined" @click="openEnterpriseAdmin">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="4" y="3" width="16" height="18" rx="2" /><path d="M9 8h6m-6 4h6m-6 4h6" /></svg>
          <span>企业管理员</span>
        </button>
        </template>
        <button v-if="accountAccess || inAccess && domain === 'account' && !accessLanding" type="button"
          :aria-current="inAccess && !accessLanding && domain === 'account' ? 'page' : undefined" @click="openAccountAdmin(accountDirectoryAccess ? accountAdminPath : organizationAdminPath)">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 22s7-3 7-10V5l-7-3-7 3v7c0 7 7 10 7 10z" /><path d="m9 12 2 2 4-4" /></svg>
          <span>{{ platformOnly ? '超级管理员' : '账号运维' }}</span>
        </button>
      </nav>
      <div v-if="signedIn && !platformOnly && availableDomains.some(item => !credentials[item])" class="connections">
        <button v-for="item in availableDomains.filter(value => !credentials[value])" :key="item" type="button" :disabled="pending" @click="login(item)">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4M10 17l5-5-5-5M15 12H3" /></svg>
          <span>授权{{ serviceNames[item] }}</span>
        </button>
      </div>
    </aside>
    <main id="main" class="sheet" tabindex="-1">
      <p v-if="notice && (signedIn || missingPage)" role="status" class="notice">{{ notice }}</p>
      <p v-for="item in authorizationDomains.filter(value => (!platformOnly || value === 'account') && failure[value])" :key="item" role="status" class="notice">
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
        <h1>{{ inAccess ? accessHeading : availableDomains.includes('psi') ? '进销存工作台' : '财务工作台' }}</h1>
        <p v-if="logoutState === 'redirecting'" role="status" class="loading-bar">
          <span class="spinner" aria-hidden="true" />正在转到账号中心确认退出…
        </p>
        <p v-else-if="logoutState === 'retry'" role="status" class="notice welcome-notice">
          工作台已退出。账号中心退出仍需确认。
        </p>
        <p v-else>{{ !initialized ? '正在检查登录会话…' : accessLanding ? '选择管理入口。企业成员管理请先登录对应的业务。'
          : inAccess ? '登录后核对当前账号的管理权限。' : '登录后访问所属企业的库存、采购与财务业务。' }}</p>
        <p v-if="notice && !logoutState" role="status" class="notice welcome-notice">
          <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9" /><path d="M12 8v5M12 16h.01" /></svg>
          <span>{{ notice }}</span>
        </p>
        <div v-if="logoutState === 'retry'" class="actions welcome-actions">
          <button type="button" class="primary welcome-cta welcome-cta-wide" @click="logout">重试统一退出</button>
        </div>
        <div v-else-if="initialized && !logoutState" class="actions welcome-actions">
          <a v-if="returnToWorkbenchPrimary" href="/" class="primary welcome-cta">返回工作台</a>
          <template v-if="accessLanding && servicePaths.account">
            <a :href="accountAdminPath" class="welcome-cta admin-entry-link">账号运维后台</a>
            <a :href="organizationAdminPath" class="welcome-cta admin-entry-link">超级管理员后台</a>
          </template>
          <button v-for="(item, index) in visibleLoginDomains" :key="item" type="button" :disabled="pending"
            class="welcome-cta" :class="{ primary: index === 0 && !returnToWorkbenchPrimary && !accessLanding }"
            @click="login(item, item === 'account' && adminAuthorizationDenied ? 'login' : 'consent')">
            <svg v-if="item === 'psi'" class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /><path d="m3.3 7 8.7 5 8.7-5M12 22V12" /></svg>
            <svg v-else class="icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="2" y="5" width="20" height="14" rx="2" /><path d="M2 10h20" /></svg>
            <span>{{ item !== 'account' ? '登录' + serviceNames[item] : adminAuthorizationDenied ? '切换账号登录'
              : locationIsAccountDirectory ? '登录账号运维后台' : '登录超级管理员后台' }}</span>
          </button>
        </div>
        <p v-else-if="!initialized && !logoutState" class="loading-bar"><span class="spinner" aria-hidden="true" />请稍候</p>
        <p class="welcome-foot">
          <span>经由统一账号中心认证</span>
          <a v-if="canReturnToWorkbench && initialized && !logoutState && !returnToWorkbenchPrimary" href="/">
            <span aria-hidden="true">←</span> 返回工作台
          </a>
          <a v-if="!inAccess && initialized && !logoutState && servicePaths.account" :href="accessPath">管理员后台</a>
          <a v-else-if="returnToWorkbenchPrimary && initialized && !logoutState" :href="accessPath">选择管理入口</a>
        </p>
      </div>
      <template v-else-if="inAccess">
        <div v-if="accessLanding" class="welcome">
          <h1>管理员后台</h1>
          <p v-if="accessPending" role="status">正在核对管理权限…</p>
          <p v-else>{{ accountAccessError || psiAccessError || financeAccessError || '当前账号没有可用的管理权限。' }}</p>
          <div v-if="!accessPending" class="actions admin-entry-actions">
            <a v-if="servicePaths.account && !credentials.account" :href="accountAdminPath" @click.prevent="openAccountAdmin(accountAdminPath)">进入账号运维后台</a>
            <a v-if="servicePaths.account && !credentials.account" :href="organizationAdminPath" @click.prevent="openAccountAdmin(organizationAdminPath)">进入超级管理员后台</a>
            <button v-if="credentials.account" type="button" @click="accountAccessRefresh++">刷新账号权限</button>
            <button v-if="workspace && (credentials.psi || credentials.finance)" type="button" @click="psiAccessRefresh++; financeAccessRefresh++">刷新企业权限</button>
          </div>
        </div>
        <template v-else-if="domain === 'account'">
          <OrganizationOperations v-if="organizationAdminPage && organizationAccess && servicePaths.psi"
            :key="navigationRevision" ref="organizationPage" :read="readOrganizations" :write="writeOrganizations"
            :lookup="readAccount"
            @recheck="accountAccessRefresh++" />
          <AccountOperations v-else-if="!organizationAdminPage && accountDirectoryAccess && accountPermissions" :key="navigationRevision" ref="accountPage"
            :capabilities="accountPermissions.capabilities" :actor="accountPermissions.sub" :read="readAccount" :write="writeAccount" @recheck="accountAccessRefresh++" />
          <div v-else class="welcome">
            <h1>{{ organizationAdminPage ? '企业管理' : '账号运维后台' }}</h1>
            <template v-if="organizationAdminPage && accountPermissions">
              <p>{{ servicePaths.psi ? '企业管理需要单独授权。' : '当前工作台尚未启用进销存服务。' }}</p>
              <button v-if="servicePaths.psi" type="button" :disabled="pending" @click="login('account')">授权企业管理</button>
            </template>
            <template v-else>
            <p v-if="accountAccessPending" role="status">正在核对全局账号管理权限…</p>
            <p v-else role="status">{{ accountAccessError || (servicePaths.account
              ? (organizationAdminPage ? '请授权访问企业管理。' : '请授权访问账号运维。') : '当前工作台尚未启用管理员服务。') }}</p>
            <button v-if="credentials.account && !accountAccessPending" type="button" @click="accountAccessRefresh++">重新核对权限</button>
            <button v-else-if="!credentials.account && servicePaths.account" type="button" :disabled="pending"
              @click="login('account', adminAuthorizationDenied ? 'login' : 'consent')">{{ adminAuthorizationDenied ? '切换账号登录' : organizationAdminPage ? '授权企业管理' : '授权账号运维' }}</button>
            <a v-if="adminAuthorizationDenied && availableDomains.length" href="/">返回工作台</a>
            </template>
          </div>
        </template>
        <template v-else>
          <nav v-if="enterpriseAdminLinks.length" class="admin-tabs" aria-label="企业管理员后台">
            <a v-for="item in enterpriseAdminLinks" :key="item.path" :href="enterpriseAdminHref(item.path)"
              :aria-current="domain === item.domain ? 'page' : undefined"
              @click.prevent="chooseDomain(item.domain, 'members')">{{ item.label }}</a>
          </nav>
          <MemberOperations v-if="workspace && (domain === 'psi' ? memberAccess : financeMemberAccess)"
            :key="`${domain}:${orgId}:${navigationRevision}:${domain === 'psi' ? psiAccessRefresh : financeAccessRefresh}`" ref="memberPage" :domain="domain"
            :organization="workspace.name" :access="(domain === 'psi' ? psiAccess : financePermissions)?.capabilities ?? []"
            :actor="(domain === 'psi' ? psiAccess : financePermissions)?.member_id"
            :read="domain === 'psi' ? readInventory : readFinance" :write="domain === 'psi' ? writePurchase : writeFinance"
            @recheck="recheckEnterpriseAdmin" />
          <div v-else class="welcome">
            <h1>企业管理员后台</h1>
            <p v-if="domain === 'psi' ? psiAccessPending : financeAccessPending" role="status">正在核对当前企业的管理权限…</p>
            <p v-else-if="!servicePaths[domain]">当前工作台尚未启用{{ serviceNames[domain] }}服务。</p>
            <template v-else-if="!credentials[domain]">
              <p>请授权{{ serviceNames[domain] }}后核对企业管理权限。</p>
              <button type="button" :disabled="pending" @click="login(domain)">授权{{ serviceNames[domain] }}</button>
            </template>
            <template v-else-if="!workspace">
              <p v-if="loadingDomains.length" role="status">正在读取所属企业…</p>
              <p v-else>请选择当前账号有权访问的企业。</p>
            </template>
            <template v-else>
              <p role="status">{{ (domain === 'psi' ? psiAccessError : financeAccessError) || '当前岗位没有此企业的成员管理权限。' }}</p>
              <button type="button" @click="recheckEnterpriseAdmin">重新核对权限</button>
            </template>
          </div>
        </template>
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
              <OperationsPanel v-else-if="domain === 'psi' && psiAccess && operationsModule"
                :key="`${psiModule}:${orgId}:${navigationRevision}`" ref="operationsPage"
                :resources="operationsModule.resources" :title="operationsModule.title"
                :access="psiAccess" :read="readInventory" :write="writePurchase" />

              <PurchaseReceipts v-else-if="purchaseAccess && domain === 'psi' && psiModule === 'purchase'"
                :key="`${orgId}:${navigationRevision}`" ref="purchasePage" :read="readInventory" :write="writePurchase"
                :initial-access="navigationAccess" :organization-name="workspace?.name" :agent-enabled="!!agentPath" :assistant-open="agentOverPurchase"
                @ask="openAgentPanel" @close-assistant="closeAgentPanel">
                <template #assistant>
                  <AgentView v-if="agentOverPurchase && agentPanelProps" :key="orgId" v-bind="agentPanelProps"
                    @authorize="allowAgent" @close="closeAgentPanel" @open-record="openAgentRecord"
                    @open-purchase-payment="openPurchasePayment" />
                </template>
              </PurchaseReceipts>
              <SalesFulfillment v-else-if="salesAccess && domain === 'psi' && psiModule === 'sales'"
                :key="`${orgId}:${navigationRevision}`" ref="salesPage" :initial-access="navigationAccess" :read="readInventory" :write="writePurchase" />
              <InventoryView v-else-if="inventoryAccess && domain === 'psi' && psiModule === 'inventory'" :key="`${orgId}:${navigationRevision}`" :initial-access="navigationAccess" :read="readInventory"
                :agent-enabled="!!agentPath" @ask="openAgentPanel" @open-source="openStockSource" />
              <div v-else-if="workspace?.domains.includes('psi') && domain === 'psi'" class="welcome">
                <h1>进销存权限</h1>
                <p v-if="psiAccessPending" role="status">正在核对当前企业的进销存权限…</p>
                <p v-else-if="psiAccessError" role="status">{{ psiAccessError }}</p>
                <p v-else-if="inventoryAccess || purchaseAccess || salesAccess || warehouseAccess || qualityAccess || catalogAccess || memberAccess">当前岗位无法打开此模块。请从业务模块选择可用入口。</p>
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
