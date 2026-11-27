<script setup lang="ts">
import type { Mutation, Query } from './api'
import type { Access, Credential, Domain, Organization, Workspace } from './types'
import { computed, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import { allPages, ApiError, message, request } from './api'
import { authorizeAdditional, forgetSession, handleCallback, handleLogoutCallback, rememberedDomain, rememberSession, signIn, signOut } from './auth'
import { serviceNames, servicePaths } from './config'
import FinanceAccess from './FinanceAccess.vue'
import InventoryView from './InventoryView.vue'
import PurchaseReceipts from './PurchaseReceipts.vue'

const availableDomains = (['psi', 'finance'] as const).filter(domain => servicePaths[domain])
const credentials = shallowRef<Partial<Record<Domain, Credential>>>({})
const directories = shallowRef<Partial<Record<Domain, Organization[]>>>({})
const failure = shallowRef<Partial<Record<Domain, string>>>({})
const loadingDomains = shallowRef<Domain[]>([])
const orgId = ref(new URLSearchParams(location.search).get('org') || '')
const domain = ref<Domain>(location.pathname.startsWith('/finance') ? 'finance' : 'psi')
const purchasing = ref(location.pathname === '/purchasing/receipts')
const purchasePage = ref<{ canLeave: () => boolean }>()
const notice = ref('')
const pending = ref(false)
const initialized = ref(false)
const signedIn = computed(() => Object.keys(credentials.value).length > 0)
const broadcast = new BroadcastChannel('psi-workbench-session')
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
  return [...list.values()].sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))
})
const workspace = computed(() => organizations.value.find(item => item.id === orgId.value))
const purchaseAccess = ref(false)

function updateUrl(clearFilters = true): void {
  const url = new URL(location.href)
  url.pathname = domain.value === 'finance' ? '/finance' : purchasing.value ? '/purchasing/receipts' : '/warehouse/inventory'
  if (orgId.value) url.searchParams.set('org', orgId.value)
  else url.searchParams.delete('org')
  if (clearFilters) {
    for (const field of ['warehouse', 'sku', 'quality', 'order', 'receipt']) url.searchParams.delete(field)
  }
  history.replaceState(null, '', url)
}

function selectOrg(id: string): void {
  if (purchasePage.value && !purchasePage.value.canLeave()) {
    const select = document.getElementById('organization') as HTMLSelectElement | null
    if (select) select.value = orgId.value
    return
  }
  scope.abort()
  scope = new AbortController()
  const entry = organizations.value.find(o => o.id === id)
  orgId.value = entry?.id || ''
  if (entry && !entry.domains.includes(domain.value)) domain.value = entry.domains[0]
  updateUrl()
}

function chooseDomain(value: Domain, purchase = false): void {
  if (domain.value === value && purchasing.value === purchase) return
  if (purchasePage.value && !purchasePage.value.canLeave()) return
  scope.abort()
  scope = new AbortController()
  domain.value = value
  purchasing.value = purchase
  updateUrl()
}

function scheduleExpiry(): void {
  clearTimeout(expiry)
  const values = Object.values(credentials.value)
  if (!values.length) return
  expiry = setTimeout(() => {
    const now = Date.now()
    for (const source of availableDomains) {
      if ((credentials.value[source]?.expiresAt || Infinity) <= now) {
        dropDomain(source, '会话已过期，请重新授权。')
      }
    }
    scheduleExpiry()
  }, Math.max(0, Math.min(...values.map(item => item.expiresAt)) - Date.now()))
}

function dropDomain(source: Domain, explanation: string): void {
  const current = { ...credentials.value }
  delete current[source]
  credentials.value = current
  directories.value = { ...directories.value, [source]: undefined }
  failure.value = { ...failure.value, [source]: explanation }
}

async function read<T>(source: Domain, org: string | undefined, path: string, signal: AbortSignal, query?: Query, mutation?: Mutation): Promise<T> {
  if (org && orgId.value !== org) throw new DOMException('Organization changed', 'AbortError')
  const credential = credentials.value[source]
  if (!credential) throw new ApiError(401)
  const scoped = AbortSignal.any(org ? [session.signal, scope.signal, signal] : [session.signal, signal])
  try {
    const value = await request<T>(source, credential, path, org, scoped, query, mutation)
    scoped.throwIfAborted()
    if (credentials.value[source] !== credential || (org && orgId.value !== org)) {
      throw new DOMException('Authorization changed', 'AbortError')
    }
    return value
  }
  catch (error) {
    if (error instanceof ApiError && error.status === 401 && credentials.value[source] === credential) {
      dropDomain(source, message(error))
    }
    throw error
  }
}

watch([() => workspace.value?.domains.includes('psi') ? orgId.value : '', domain, purchasing], ([org], _, onCleanup) => {
  purchaseAccess.value = false
  if (!org) return
  const request = new AbortController()
  onCleanup(() => request.abort())
  void read<Access>('psi', org, 'me/access', request.signal).then(access => {
    if (!request.signal.aborted) purchaseAccess.value = access.capabilities.includes('purchase.read')
  }).catch(() => {})
})

async function loadDirectory(source: Domain): Promise<void> {
  const signal = session.signal
  loadingDomains.value = [...loadingDomains.value, source]
  failure.value = { ...failure.value, [source]: undefined }
  try {
    const items = await allPages<Organization>((path, query) => read(source, undefined, path, signal, query), 'me/organizations')
    signal.throwIfAborted()
    directories.value = { ...directories.value, [source]: items }
    if (!orgId.value && organizations.value.length) {
      orgId.value = organizations.value[0].id
      if (!organizations.value[0].domains.includes(domain.value)) domain.value = organizations.value[0].domains[0]
      updateUrl(false)
    }
  }
  catch (error) {
    if (!signal.aborted) failure.value = { ...failure.value, [source]: message(error) }
  }
  finally {
    if (!signal.aborted) loadingDomains.value = loadingDomains.value.filter(item => item !== source)
  }
}

async function login(source: Domain): Promise<void> {
  pending.value = true
  notice.value = ''
  const active = session.signal
  try {
    if (!signedIn.value) await signIn(source, false, active)
    else {
      const identity = Object.values(credentials.value).find(Boolean)!
      const credential = await authorizeAdditional(source, active)
      active.throwIfAborted()
      if (identity.subject !== credential.subject || identity.sessionId !== credential.sessionId) {
        clearSession()
        notice.value = '账号中心会话已切换，请重新登录。'
        return
      }
      credentials.value = { ...credentials.value, [source]: credential }
      scheduleExpiry()
      await loadDirectory(source)
    }
  }
  catch (error) {
    if (!active.aborted) notice.value = error instanceof Error && /请允许|窗口已关闭/.test(error.message)
      ? error.message
      : '账号授权未完成，请重试。'
  }
  finally {
    pending.value = false
  }
}

function clearSession(): void {
  session.abort()
  session = new AbortController()
  scope.abort()
  scope = new AbortController()
  clearTimeout(expiry)
  credentials.value = {}
  directories.value = {}
  failure.value = {}
  loadingDomains.value = []
  orgId.value = ''
  forgetSession()
}

async function logout(): Promise<void> {
  if (purchasePage.value && !purchasePage.value.canLeave()) return
  clearSession()
  broadcast.postMessage('logout')
  try {
    await signOut()
  }
  catch {
    notice.value = '工作台已清除会话。账号中心退出待确认，请重试。'
  }
}

broadcast.addEventListener('message', event => {
  if (event.data === 'logout') {
    clearSession()
    notice.value = '此浏览器中的工作台已退出。'
  }
})

onMounted(async () => {
  const callback = location.pathname === '/auth/callback'
  const active = session.signal
  try {
    if (handleLogoutCallback()) {
      notice.value = '已退出账号中心。'
      return
    }
    const result = await handleCallback()
    active.throwIfAborted()
    if (result) {
      rememberSession(result.domain)
      credentials.value = { [result.domain]: result.credential }
      domain.value = result.domain
      orgId.value = new URLSearchParams(location.search).get('org') || ''
      purchasing.value = location.pathname === '/purchasing/receipts'
      scheduleExpiry()
      await loadDirectory(result.domain)
    }
    else if (!callback) {
      const remembered = rememberedDomain()
      if (remembered) {
        const requested = location.pathname === '/' ? remembered : domain.value
        if (servicePaths[requested]) await signIn(requested, true, active)
      }
    }
  }
  catch {
    if (!active.aborted) {
      forgetSession()
      notice.value = '登录或退出确认未完成，请重新登录。'
    }
  }
  finally {
    initialized.value = true
  }
})
onUnmounted(() => {
  session.abort()
  clearTimeout(expiry)
  broadcast.close()
})

function scopedReader(source: Domain) {
  return computed(() => {
    const selected = orgId.value
    return <T>(path: string, signal: AbortSignal, query?: Query) => read<T>(source, selected, path, signal, query)
  })
}
const readInventory = scopedReader('psi')
const readFinance = scopedReader('finance')
const writePurchase = computed(() => {
  const selected = orgId.value
  return <T>(path: string, key: string, body: string, signal: AbortSignal) => read<T>('psi', selected, path, signal, undefined, { key, body })
})
</script>

<template>
  <a href="#main" class="skip">跳到内容</a>
  <div class="shell" :class="{ 'signed-out': !signedIn }">
    <header class="topbar">
      <a href="/" class="brand" aria-label="PSI 进销存工作台"><span class="mark" aria-hidden="true" /> PSI 进销存</a>
      <div v-if="signedIn" class="context">
        <label for="organization">当前企业</label>
        <select id="organization" aria-label="当前企业" :value="orgId" @change="selectOrg(($event.target as HTMLSelectElement).value)">
          <option value="" disabled>请选择企业</option>
          <option v-for="org in organizations" :key="org.id" :value="org.id">{{ org.name }}</option>
        </select>
        <button type="button" class="quiet" @click="logout">退出登录</button>
      </div>
    </header>
    <aside class="sidebar" aria-label="模块">
      <nav v-if="signedIn" aria-label="业务模块">
        <button v-if="workspace?.domains.includes('psi')" type="button" :aria-current="domain === 'psi' && !purchasing ? 'page' : undefined" @click="chooseDomain('psi')">库存余额</button>
        <button v-if="purchaseAccess" type="button" :aria-current="domain === 'psi' && purchasing ? 'page' : undefined" @click="chooseDomain('psi', true)">采购收货</button>
        <button v-if="workspace?.domains.includes('finance')" type="button" :aria-current="domain === 'finance' ? 'page' : undefined" @click="chooseDomain('finance')">财务权限</button>
      </nav>
      <div v-if="signedIn && availableDomains.some(item => !credentials[item])" class="connections">
        <button v-for="item in availableDomains.filter(value => !credentials[value])" :key="item" type="button" :disabled="pending" @click="login(item)">授权{{ serviceNames[item] }}</button>
      </div>
    </aside>
    <main id="main" class="sheet">
      <p v-if="notice" role="status" class="notice">{{ notice }}</p>
      <div v-if="!initialized || !signedIn" class="welcome">
        <h1>进销存工作台</h1>
        <p>{{ initialized ? '登录后查询所属企业的仓库库存和商品追溯。' : '正在检查登录会话…' }}</p>
        <div v-if="initialized" class="actions">
          <button v-for="item in availableDomains" :key="item" type="button" :disabled="pending" :class="{ primary: item === 'psi' }" @click="login(item)">登录{{ serviceNames[item] }}</button>
          <button v-if="notice.includes('退出待确认')" type="button" @click="logout">重试统一退出</button>
        </div>
      </div>
      <template v-else>
        <p v-for="item in availableDomains.filter(value => failure[value])" :key="item" role="status" class="notice">
          {{ serviceNames[item] }} · {{ failure[item] }}
          <button v-if="credentials[item]" type="button" @click="loadDirectory(item)">重试</button>
        </p>
        <p v-if="loadingDomains.length" role="status">正在加载所属企业…</p>
        <PurchaseReceipts v-if="workspace?.domains.includes('psi') && domain === 'psi' && purchasing"
          :key="orgId" ref="purchasePage" :read="readInventory" :write="writePurchase" />
        <InventoryView v-else-if="workspace?.domains.includes('psi') && domain === 'psi'" :key="orgId" :read="readInventory" />
        <FinanceAccess v-else-if="workspace?.domains.includes('finance') && domain === 'finance'" :key="orgId" :read="readFinance" />
        <div v-else-if="!loadingDomains.length" class="welcome">
          <h1>{{ organizations.length ? '选择企业' : '所属企业' }}</h1>
          <p>{{ organizations.length ? '请从当前账号已授权的企业中选择。' : '当前已授权的业务域未返回可用企业。' }}</p>
        </div>
      </template>
    </main>
  </div>
</template>
