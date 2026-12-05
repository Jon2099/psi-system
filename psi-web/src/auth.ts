// @env browser
import type { Credential, Domain } from './types'
import * as oauth from 'oauth4webapi'
import { agentAudience, agentScopes, audiences, issuers, oidcClientId } from './config'
import { isWorkbenchPath } from './navigation'
import type { AgentCredential } from './agent-api'
import { AgentKey, AgentKeyUnavailable, authorizationLifetime } from './agent-keys'
import { ApiError } from './api'
import { enableBusinessRefresh } from './business-refresh'
import { authorizationMemory, uuid } from './authorization-memory'

export class AuthorizationWindowError extends Error {}
export class AuthorizationResumeRejected extends Error {}

export function isAuthorizationDenied(error: unknown): boolean {
  return error instanceof oauth.AuthorizationResponseError && error.error === 'access_denied'
}

type Identity = Pick<Credential, 'subject' | 'sessionId' | 'loginName'>

interface Authorization {
  domain: Domain | 'agent'
  org?: string
  dpopJkt?: string
  state: string
  nonce: string
  verifier: string
  createdAt: number
  returnPath: string
  logoutGeneration?: string
  resume?: Identity & { grantId: string }
}

const client: oauth.Client = { client_id: oidcClientId, id_token_signed_response_alg: 'RS256' }
const callbackPath = '/auth/callback'
const logoutPath = '/auth/logged-out'
const transactionKey = 'psi-oidc-transaction'
const logoutKey = 'psi-oidc-logout'
const resumeKey = 'psi-oidc-resume'
export const logoutGenerationKey = 'psi-workbench-logout'
const loginNameScope = 'account.self.login_name'
const callbackUrl = new URL(callbackPath, location.origin)
const logoutUrl = new URL(logoutPath, location.origin)
const grants = authorizationMemory(browserStorage('localStorage'), browserStorage('sessionStorage'), issuers.account, oidcClientId, logoutGeneration)

function browserStorage(kind: 'localStorage' | 'sessionStorage'): Storage | undefined {
  try { return window[kind] }
  catch { /* Browser settings can block storage. */ }
}

async function discovery(): Promise<oauth.AuthorizationServer> {
  const issuer = new URL(issuers.account)
  const response = await oauth.discoveryRequest(issuer, { signal: AbortSignal.timeout(12_000) })
  const server = await oauth.processDiscoveryResponse(issuer, response)
  for (const endpoint of [server.authorization_endpoint, server.token_endpoint, server.jwks_uri, server.end_session_endpoint]) {
    if (!endpoint || new URL(endpoint).origin !== issuer.origin) {
      throw new Error('账号服务端点与登记的签发方不一致')
    }
  }
  return server
}

function transaction(domain: Authorization['domain']): Authorization {
  return {
    domain,
    state: oauth.generateRandomState(),
    nonce: oauth.generateRandomNonce(),
    verifier: oauth.generateRandomCodeVerifier(),
    createdAt: Date.now(),
    returnPath: location.pathname + location.search,
    logoutGeneration: logoutGeneration(),
  }
}

export function logoutGeneration(): string {
  try { return localStorage.getItem(logoutGenerationKey) ?? '' }
  catch { return '' }
}

export function recordLogout(): string {
  const generation = oauth.generateRandomState()
  try { localStorage.setItem(logoutGenerationKey, generation) }
  catch { /* The broadcast still reaches open tabs when storage is unavailable. */ }
  return generation
}

function checkLoginGeneration(flow: Authorization): void {
  if ((flow.logoutGeneration ?? '') !== logoutGeneration()) throw new Error('工作台会话已退出')
}

function resource(domain: Authorization['domain']): string {
  if (domain === 'agent') return import.meta.env.VITE_AGENT_RESOURCE || `${issuers.account}/resources/${agentAudience}`
  const configured = domain === 'psi' ? import.meta.env.VITE_PSI_RESOURCE
    : domain === 'finance' ? import.meta.env.VITE_FINANCE_RESOURCE : import.meta.env.VITE_ACCOUNT_ADMIN_RESOURCE
  return configured || `${issuers.account}/resources/${audiences[domain]}`
}

function platformAuthorization(flow: Authorization): boolean {
  return new URL(flow.returnPath, location.origin).pathname !== '/access/accounts'
}

type SignInPrompt = 'none' | 'consent' | 'login'

async function authorizationUrl(flow: Authorization, prompt: SignInPrompt, organizationAdmin = platformAuthorization(flow)): Promise<URL> {
  const server = await discovery()
  const url = new URL(server.authorization_endpoint!)
  const scopes = ['openid']
  if (flow.domain === 'agent') scopes.push(...agentScopes.split(/\s+/).filter(Boolean))
  else {
    if (flow.domain === 'account') {
      if (organizationAdmin) scopes.push('organization.admin')
      else scopes.push('account.admin', 'account.read')
    }
    if (flow.domain !== 'account' && server.scopes_supported?.includes(loginNameScope)) scopes.push(loginNameScope)
    if (import.meta.env.VITE_BUSINESS_REFRESH !== 'false' && server.scopes_supported?.includes('offline_access')) scopes.push('offline_access')
  }
  url.search = new URLSearchParams({
    client_id: client.client_id,
    response_type: 'code',
    redirect_uri: callbackUrl.href,
    scope: [...new Set(scopes)].join(' '),
    resource: resource(flow.domain),
    state: flow.state,
    nonce: flow.nonce,
    code_challenge: await oauth.calculatePKCECodeChallenge(flow.verifier),
    code_challenge_method: 'S256',
    prompt,
  }).toString()
  if (flow.domain === 'agent' && flow.org && flow.dpopJkt) {
    url.searchParams.set('org_id', flow.org)
    url.searchParams.set('dpop_jkt', flow.dpopJkt)
  }
  return url
}

export async function signIn(domain: Domain, prompt: SignInPrompt, signal?: AbortSignal): Promise<void> {
  const flow = transaction(domain)
  const url = await authorizationUrl(flow, prompt)
  signal?.throwIfAborted()
  checkLoginGeneration(flow)
  sessionStorage.setItem(transactionKey, JSON.stringify(flow))
  if (prompt === 'none') location.replace(url)
  else location.assign(url)
}

export async function resumeByNavigation(
  domain: Domain, grantId: string, saved: Identity & { generation: string }, signal: AbortSignal,
): Promise<void> {
  const flow = transaction(domain)
  if (!uuid.test(grantId) || saved.generation !== flow.logoutGeneration) throw new AuthorizationResumeRejected()
  flow.resume = { grantId, subject: saved.subject, sessionId: saved.sessionId }
  const url = await authorizationUrl(flow, 'none')
  url.searchParams.set('resume_grant_id', grantId)
  signal.throwIfAborted()
  checkLoginGeneration(flow)
  sessionStorage.setItem(transactionKey, JSON.stringify(flow))
  location.replace(url.href)
}

async function exchange(flow: Authorization, url: URL): Promise<Credential> {
  if (flow.domain === 'agent') throw new Error('Agent 授权需要 DPoP')
  checkLoginGeneration(flow)
  const domain = flow.domain
  if (Date.now() - flow.createdAt > authorizationLifetime || url.origin !== callbackUrl.origin || url.pathname !== callbackPath) {
    throw new Error('登录请求已过期')
  }
  const server = await discovery()
  const params = oauth.validateAuthResponse(server, client, url, flow.state)
  const response = await oauth.authorizationCodeGrantRequest(
    server, client, oauth.None(), params, callbackUrl.href, flow.verifier,
    { signal: AbortSignal.timeout(12_000) },
  )
  const result = await oauth.processAuthorizationCodeResponse(server, client, response, {
    requireIdToken: true,
    expectedNonce: flow.nonce,
  })
  await oauth.validateApplicationLevelSignature(server, response, { signal: AbortSignal.timeout(12_000) })
  const identity = oauth.getValidatedIdTokenClaims(result)
  if (!identity || typeof identity.sid !== 'string' || result.token_type.toLowerCase() !== 'bearer') {
    throw new Error('登录凭据不符合工作台要求')
  }
  const { sub: subject, sid: sessionId } = identity
  const loginName = typeof identity.preferred_username === 'string' ? identity.preferred_username.trim() : undefined
  async function validate(tokens: oauth.TokenEndpointResponse, signal: AbortSignal) {
    if (tokens.token_type.toLowerCase() !== 'bearer') throw new Error('业务授权类型不一致')
    const access = await oauth.validateJwtAccessToken(server, new Request(location.origin, {
      headers: { Authorization: `Bearer ${tokens.access_token}` },
    }), audiences[domain], { signal })
    if (access.sub !== subject || access.sid !== sessionId || access.client_id !== oidcClientId
      || typeof access.grant_id !== 'string' || !access.grant_id) {
      throw new Error('身份与业务授权不一致')
    }
    const reported = typeof tokens.expires_in === 'number' ? Date.now() + tokens.expires_in * 1000 : Infinity
    const expiresAt = Math.min(access.exp * 1000, reported)
    if (expiresAt <= Date.now()) throw new Error('登录凭据已过期')
    return { expiresAt, grantId: access.grant_id }
  }

  const initial = await validate(result, AbortSignal.timeout(12_000))
  checkLoginGeneration(flow)
  return enableBusinessRefresh({
    accessToken: result.access_token, grantId: initial.grantId, subject, sessionId,
    authorizationGeneration: flow.logoutGeneration ?? '', expiresAt: initial.expiresAt, loginName: loginName || undefined,
  }, result.refresh_token, async (token, signal) => {
    checkLoginGeneration(flow)
    const response = await oauth.refreshTokenGrantRequest(server, client, oauth.None(), token, { signal })
    const next = await oauth.processRefreshTokenResponse(server, client, response)
    const renewed = await validate(next, signal)
    if (renewed.grantId !== initial.grantId) throw new Error('业务授权已切换')
    checkLoginGeneration(flow)
    return { accessToken: next.access_token, expiresAt: renewed.expiresAt, refreshToken: next.refresh_token }
  })
}

export async function handleCallback(): Promise<{ domain: Domain, credential: Credential } | { accountDenied: true } | null> {
  const url = new URL(location.href)
  if (url.pathname !== callbackPath) return null
  history.replaceState(null, '', '/')
  if (window.opener) {
    window.opener.postMessage({ kind: 'psi-oidc-callback', url: url.href }, location.origin)
    window.close()
    return null
  }
  const raw = sessionStorage.getItem(transactionKey)
  sessionStorage.removeItem(transactionKey)
  if (!raw) throw new Error('缺少对应的登录请求')
  const flow: Authorization = JSON.parse(raw)
  if (flow.domain === 'agent') throw new Error('Agent 授权须从企业工作台打开')
  const domain = flow.domain
  const destination = new URL(flow.returnPath, location.origin)
  if (destination.origin === location.origin && isWorkbenchPath(destination.pathname)) {
    history.replaceState(null, '', destination)
  }
  let credential: Credential
  try {
    credential = await exchange(flow, url)
  }
  catch (error) {
    if (flow.resume && error instanceof oauth.AuthorizationResponseError
      && ['access_denied', 'consent_required', 'login_required'].includes(error.error)) {
      grants.forget(domain, flow.resume.grantId)
    }
    if (domain === 'account' && isAuthorizationDenied(error)) return { accountDenied: true }
    throw error
  }
  if (flow.resume && (credential.subject !== flow.resume.subject || credential.sessionId !== flow.resume.sessionId)) {
    grants.forget(domain, flow.resume.grantId)
    throw new AuthorizationResumeRejected()
  }
  return { domain, credential }
}

export function rememberSession(domain: Domain): void {
  sessionStorage.setItem(resumeKey, `${domain}:${logoutGeneration()}`)
}

export function rememberedDomain(): Domain | null {
  const [domain, generation = ''] = (sessionStorage.getItem(resumeKey) || '').split(':')
  if (generation === logoutGeneration() && (domain === 'psi' || domain === 'finance' || domain === 'account')) return domain
  sessionStorage.removeItem(resumeKey)
  return null
}

export const rememberedAuthorizations = grants.remembered
export const forgetAuthorization = grants.forget

export function rememberAuthorization(source: Domain | 'agent', credential: Credential, organization?: string): void {
  const { subject, sessionId, grantId, authorizationGeneration: generation } = credential
  grants.remember(source, { subject, sessionId, generation }, grantId, organization)
}

export function forgetPageSession(): void {
  grants.clearTab()
  try {
    sessionStorage.removeItem(resumeKey)
    sessionStorage.removeItem(transactionKey)
  }
  catch { /* Browser settings can block storage. */ }
}

export const forgetRememberedAuthorizations = grants.clear

async function popupAuthorization<T>(
  flow: Authorization,
  signal: AbortSignal,
  redeem: (flow: Authorization, url: URL) => Promise<T>,
  prepare?: () => Promise<void>,
): Promise<T> {
  const popup = window.open('about:blank', '', 'popup,width=540,height=700')
  if (!popup) throw new AuthorizationWindowError('请允许工作台打开账号授权窗口')
  const controller = new AbortController()
  try {
    await prepare?.()
    const url = await authorizationUrl(flow, 'consent')
    signal.throwIfAborted()
    const callback = new Promise<URL>((resolve, reject) => {
      const expire = window.setInterval(() => {
        if (popup.closed || Date.now() - flow.createdAt > authorizationLifetime) {
          reject(new AuthorizationWindowError('账号授权窗口已关闭或过期'))
        }
      }, 500)
      controller.signal.addEventListener('abort', () => clearInterval(expire), { once: true })
      signal.addEventListener('abort', () => reject(signal.reason), { once: true, signal: controller.signal })
      window.addEventListener('message', (event: MessageEvent) => {
        if (event.origin === location.origin && event.source === popup
          && event.data?.kind === 'psi-oidc-callback' && typeof event.data.url === 'string') {
          resolve(new URL(event.data.url))
        }
      }, { signal: controller.signal })
    })
    popup.location.replace(url.href)
    return await redeem(flow, await callback)
  }
  finally {
    controller.abort()
    popup.close()
  }
}

export function authorizeAdditional(domain: Domain, signal: AbortSignal): Promise<Credential> {
  return popupAuthorization(transaction(domain), signal, exchange)
}

async function resumeCallback(flow: Authorization, grantId: string, signal: AbortSignal, organizationAdmin = platformAuthorization(flow)): Promise<URL> {
  if (!uuid.test(grantId)) throw new AuthorizationResumeRejected()
  const authorize = await authorizationUrl(flow, 'none', organizationAdmin)
  const body = authorize.searchParams
  body.set('grant_id', grantId)
  const endpoint = new URL(authorize)
  endpoint.pathname = endpoint.pathname.replace(/\/$/, '') + '/resume'
  endpoint.search = ''
  const response = await fetch(endpoint, {
    method: 'POST', body, credentials: 'include', redirect: 'error',
    signal: AbortSignal.any([signal, AbortSignal.timeout(12_000)]),
  })
  if (!response.ok) throw new Error('恢复授权暂不可用')
  const { code, error, state, iss } = await response.json()
  signal.throwIfAborted()
  checkLoginGeneration(flow)
  if (state !== flow.state || iss !== issuers.account) throw new Error('恢复授权响应与请求不一致')
  if (typeof error === 'string') throw new AuthorizationResumeRejected(error)
  if (typeof code !== 'string' || !code) throw new Error('恢复授权响应缺少授权码')
  const callback = new URL(callbackUrl)
  callback.search = new URLSearchParams({ code, state, iss }).toString()
  return callback
}

export async function resumeBusiness(
  domain: Domain, grantId: string, expected: Identity & { generation: string }, signal: AbortSignal,
): Promise<Credential> {
  const flow = transaction(domain)
  if (expected.generation !== flow.logoutGeneration) throw new AuthorizationResumeRejected()
  const callback = await resumeCallback(flow, grantId, signal).catch((cause: unknown) => {
    if (domain === 'account' && cause instanceof AuthorizationResumeRejected && ['consent_required', 'access_denied'].includes(cause.message)) {
      return resumeCallback(flow, grantId, signal, !platformAuthorization(flow))
    }
    throw cause
  })
  const credential = await exchange(flow, callback)
  signal.throwIfAborted()
  if (credential.subject !== expected.subject || credential.sessionId !== expected.sessionId) {
    throw new AuthorizationResumeRejected()
  }
  return credential
}

async function nonceRetry<T>(send: () => Promise<T>): Promise<T> {
  try { return await send() }
  catch (error) {
    if (oauth.isDPoPNonceError(error)) return send()
    throw error
  }
}

async function checkAgentIntake(response: Response): Promise<void> {
  if (response.status !== 503) return
  const body = await response.clone().json().catch(() => null)
  if (body?.error === 'temporarily_unavailable') throw new ApiError(503, 'DPOP_REPLAY_UNAVAILABLE')
}

export async function authorizeAgent(
  org: string, expected: Identity, signal: AbortSignal, resumeGrant?: string,
): Promise<AgentCredential> {
  const flow: Authorization = { ...transaction('agent'), org }
  const key = new AgentKey(flow.state, { issuer: issuers.account, clientId: oidcClientId, organization: org })
  const prepare = async () => {
    const keys = await oauth.generateKeyPair('ES256', { extractable: false })
    flow.dpopJkt = await oauth.DPoP(client, keys).calculateThumbprint()
    await key.save(keys, flow.createdAt)
  }
  try {
    if (resumeGrant) {
      await prepare()
      return await redeemAgent(flow, await resumeCallback(flow, resumeGrant, signal), key, expected, signal)
    }
    return await popupAuthorization(flow, signal, (_, url) => redeemAgent(flow, url, key, expected, signal), prepare)
  }
  catch (error) {
    await key.remove().catch(() => {})
    throw error
  }
}

async function redeemAgent(
  flow: Authorization, url: URL, key: AgentKey, expected: Pick<Credential, 'subject' | 'sessionId' | 'loginName'>, signal: AbortSignal,
): Promise<AgentCredential> {
  if (!flow.org || !flow.dpopJkt || Date.now() - flow.createdAt > authorizationLifetime
    || url.origin !== callbackUrl.origin || url.pathname !== callbackPath) throw new Error('登录请求已过期')
  checkLoginGeneration(flow)
  const org = flow.org
  const server = await discovery()
  const params = oauth.validateAuthResponse(server, client, url, flow.state)
  const keys = await key.pending()
  signal.throwIfAborted()
  const tokenDpop = oauth.DPoP(client, keys)
  const resourceDpop = oauth.DPoP(client, keys)
  if (await tokenDpop.calculateThumbprint() !== flow.dpopJkt) throw new AgentKeyUnavailable()
  const result = await nonceRetry(async () => {
    const response = await oauth.authorizationCodeGrantRequest(
      server, client, oauth.None(), params, callbackUrl.href, flow.verifier,
      { DPoP: tokenDpop, signal: AbortSignal.any([signal, AbortSignal.timeout(12_000)]) },
    )
    await checkAgentIntake(response)
    const tokens = await oauth.processAuthorizationCodeResponse(server, client, response, {
      requireIdToken: true, expectedNonce: flow.nonce,
    })
    await oauth.validateApplicationLevelSignature(server, response, { signal: AbortSignal.timeout(12_000) })
    return tokens
  })
  const identity = oauth.getValidatedIdTokenClaims(result)
  if (!identity || identity.sub !== expected.subject || identity.sid !== expected.sessionId) {
    throw new AuthorizationWindowError('账号中心会话已切换，请重新登录。')
  }
  const { subject, sessionId, loginName } = expected
  async function validate(tokens: oauth.TokenEndpointResponse) {
    if (tokens.token_type.toLowerCase() !== 'dpop') throw new Error('Agent 需要持钥授权')
    // Build a local proof for oauth4webapi to verify the bound JWT without sending it anywhere.
    let claims: oauth.JWTAccessTokenClaims | undefined
    await oauth.protectedResourceRequest(tokens.access_token, 'GET', new URL(location.origin), undefined, undefined, {
      DPoP: resourceDpop,
      [oauth.customFetch]: async (target, init) => {
        claims = await oauth.validateJwtAccessToken(server, new Request(target, init as RequestInit), agentAudience, {
          requireDPoP: true, signal: AbortSignal.any([signal, AbortSignal.timeout(12_000)]),
        })
        return new Response(null, { status: 204 })
      },
    })
    if (!claims || claims.sub !== subject || claims.sid !== sessionId || claims.org_id !== org
      || claims.client_id !== oidcClientId || typeof claims.grant_id !== 'string' || !claims.grant_id
      || claims.exp * 1000 <= Date.now()) throw new Error('Agent 授权与企业不一致')
    return { grantId: claims.grant_id, expiresAt: claims.exp * 1000 }
  }

  const initial = await validate(result)
  const grant = { subject, sessionId, grantId: initial.grantId }
  signal.throwIfAborted()
  await key.activate(grant)
  signal.throwIfAborted()
  checkLoginGeneration(flow)
  let refresh = result.refresh_token
  let refreshing: Promise<void> | undefined
  let clearing: Promise<void> | undefined
  const cleanup = () => { void credential.dispose() }
  const credential: AgentCredential = {
    accessToken: result.access_token, grantId: initial.grantId, expiresAt: initial.expiresAt, organization: org, subject, sessionId, loginName, dpop: resourceDpop,
    authorizationGeneration: flow.logoutGeneration ?? '',
    dispose() {
      signal.removeEventListener('abort', cleanup)
      credential.accessToken = ''
      credential.expiresAt = 0
      refresh = undefined
      return clearing ??= key.remove().catch(() => {})
    },
    async ensure(active) {
      async function check() {
        try {
          await key.check(grant)
          if (!credential.accessToken) throw new AgentKeyUnavailable()
        }
        catch {
          await credential.dispose()
          throw new AgentKeyUnavailable()
        }
      }
      await check()
      active.throwIfAborted()
      if (credential.expiresAt - Date.now() > 45_000 || !refresh) return
      if (!refreshing) {
        const old = refresh
        refreshing = nonceRetry(async () => {
          const response = await oauth.refreshTokenGrantRequest(server, client, oauth.None(), old, {
            DPoP: tokenDpop, signal: AbortSignal.any([signal, AbortSignal.timeout(12_000)]),
          })
          await checkAgentIntake(response)
          const next = await oauth.processRefreshTokenResponse(server, client, response)
          const renewed = await validate(next)
          if (renewed.grantId !== grant.grantId) {
            await credential.dispose()
            throw new AgentKeyUnavailable()
          }
          await check()
          signal.throwIfAborted()
          credential.accessToken = next.access_token
          credential.expiresAt = renewed.expiresAt
          refresh = next.refresh_token
        }).finally(() => { refreshing = undefined })
      }
      await refreshing
      active.throwIfAborted()
    },
  }
  signal.addEventListener('abort', cleanup, { once: true })
  return credential
}

export function beginLogout(): string {
  const state = oauth.generateRandomState()
  sessionStorage.setItem(logoutKey, state)
  return state
}

export function hasPendingLogout(): boolean {
  try { return !!sessionStorage.getItem(logoutKey) }
  catch { return false }
}

export async function signOut(state: string): Promise<void> {
  const server = await discovery()
  const url = new URL(server.end_session_endpoint!)
  url.search = new URLSearchParams({
    client_id: oidcClientId,
    post_logout_redirect_uri: logoutUrl.href,
    state,
  }).toString()
  location.assign(url)
}

export function handleLogoutCallback(): boolean {
  const url = new URL(location.href)
  if (url.pathname !== logoutPath) return false
  history.replaceState(null, '', '/')
  const expected = sessionStorage.getItem(logoutKey)
  forgetPageSession()
  if (!expected || url.searchParams.get('state') !== expected) {
    throw new Error('无法确认统一退出结果，请重新登录后再试')
  }
  sessionStorage.removeItem(logoutKey)
  return true
}
