// @env browser
import type { Credential, Domain } from './types'
import * as oauth from 'oauth4webapi'
import { audiences, issuers, oidcClientId } from './config'

interface Authorization {
  domain: Domain
  state: string
  nonce: string
  verifier: string
  createdAt: number
  returnPath: string
}

const client: oauth.Client = { client_id: oidcClientId, id_token_signed_response_alg: 'RS256' }
const callbackPath = '/auth/callback'
const logoutPath = '/auth/logged-out'
const transactionKey = 'psi-oidc-transaction'
const logoutKey = 'psi-oidc-logout'
const resumeKey = 'psi-oidc-resume'
const callbackUrl = new URL(callbackPath, location.origin)
const logoutUrl = new URL(logoutPath, location.origin)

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

function transaction(domain: Domain): Authorization {
  return {
    domain,
    state: oauth.generateRandomState(),
    nonce: oauth.generateRandomNonce(),
    verifier: oauth.generateRandomCodeVerifier(),
    createdAt: Date.now(),
    returnPath: location.pathname + location.search,
  }
}

function resource(domain: Domain): string {
  const configured = domain === 'psi' ? import.meta.env.VITE_PSI_RESOURCE : import.meta.env.VITE_FINANCE_RESOURCE
  return configured || `${issuers.account}/resources/${audiences[domain]}`
}

async function authorizationUrl(flow: Authorization, silent: boolean): Promise<URL> {
  const server = await discovery()
  const url = new URL(server.authorization_endpoint!)
  url.search = new URLSearchParams({
    client_id: client.client_id,
    response_type: 'code',
    redirect_uri: callbackUrl.href,
    scope: 'openid',
    resource: resource(flow.domain),
    state: flow.state,
    nonce: flow.nonce,
    code_challenge: await oauth.calculatePKCECodeChallenge(flow.verifier),
    code_challenge_method: 'S256',
    ...(silent ? { prompt: 'none' } : {}),
  }).toString()
  return url
}

export async function signIn(domain: Domain, silent = false, signal?: AbortSignal): Promise<void> {
  const flow = transaction(domain)
  const url = await authorizationUrl(flow, silent)
  signal?.throwIfAborted()
  sessionStorage.setItem(transactionKey, JSON.stringify(flow))
  location.assign(url)
}

async function exchange(flow: Authorization, url: URL): Promise<Credential> {
  if (Date.now() - flow.createdAt > 10 * 60_000 || url.origin !== callbackUrl.origin || url.pathname !== callbackPath) {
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
  const access = await oauth.validateJwtAccessToken(server, new Request(location.origin, {
    headers: { Authorization: `Bearer ${result.access_token}` },
  }), audiences[flow.domain], { signal: AbortSignal.timeout(12_000) })
  if (access.sub !== identity.sub || access.sid !== identity.sid || access.client_id !== oidcClientId) {
    throw new Error('身份与业务授权不一致')
  }
  const reported = typeof result.expires_in === 'number' ? Date.now() + result.expires_in * 1000 : Infinity
  const expiresAt = Math.min(access.exp * 1000, reported)
  if (expiresAt <= Date.now()) {
    throw new Error('登录凭据已过期')
  }
  return { accessToken: result.access_token, subject: identity.sub, sessionId: identity.sid, expiresAt }
}

export async function handleCallback(): Promise<{ domain: Domain, credential: Credential } | null> {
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
  const credential = await exchange(flow, url)
  const destination = new URL(flow.returnPath, location.origin)
  if (destination.origin === location.origin && ['/', '/warehouse/inventory', '/purchasing/receipts', '/finance'].includes(destination.pathname)) {
    history.replaceState(null, '', destination)
  }
  return { domain: flow.domain, credential }
}

export function rememberSession(domain: Domain): void {
  sessionStorage.setItem(resumeKey, domain)
}

export function rememberedDomain(): Domain | null {
  const domain = sessionStorage.getItem(resumeKey)
  return domain === 'psi' || domain === 'finance' ? domain : null
}

export function forgetSession(): void {
  sessionStorage.removeItem(resumeKey)
  sessionStorage.removeItem(transactionKey)
}

export async function authorizeAdditional(domain: Domain, signal: AbortSignal): Promise<Credential> {
  const popup = window.open('about:blank', '', 'popup,width=540,height=700')
  if (!popup) throw new Error('请允许工作台打开账号授权窗口')
  const flow = transaction(domain)
  const controller = new AbortController()
  try {
    const url = await authorizationUrl(flow, false)
    signal.throwIfAborted()
    const callback = new Promise<URL>((resolve, reject) => {
      const expire = window.setInterval(() => {
        if (popup.closed || Date.now() - flow.createdAt > 10 * 60_000) {
          reject(new Error('账号授权窗口已关闭或过期'))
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
    return await exchange(flow, await callback)
  }
  finally {
    controller.abort()
    popup.close()
  }
}

export async function signOut(): Promise<void> {
  const server = await discovery()
  const url = new URL(server.end_session_endpoint!)
  const state = oauth.generateRandomState()
  sessionStorage.setItem(logoutKey, state)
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
  sessionStorage.removeItem(logoutKey)
  forgetSession()
  if (!expected || url.searchParams.get('state') !== expected) {
    throw new Error('无法确认统一退出结果，请重新登录后再试')
  }
  return true
}
