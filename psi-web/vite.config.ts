import { readFileSync } from 'node:fs'
import vue from '@vitejs/plugin-vue'
import { defineConfig, type ProxyOptions } from 'vite'

const macDevelopment = process.env.PSI_MAC_DEV === '1'
const cert = process.env.PSI_DEV_TLS_CERT
const key = process.env.PSI_DEV_TLS_KEY
const accountToken = process.env.ACCOUNT_PROXY_TOKEN
const accountRoutes = String.raw`^/(?:oauth/|session/|admin/|\.well-known/|assets/account/|(?:jwks(?:\.json)?|readyz|healthz|activation/complete|password/reset/complete|me/password)(?:\?|$))`
const proxy: Record<string, string | ProxyOptions> = {
  '/api/v1': 'http://127.0.0.1:56809',
  '/finance/api/v1': {
    target: 'http://127.0.0.1:56811',
    rewrite: path => path.replace(/^\/finance/, ''),
  },
  '/agent/api/v1': {
    target: 'http://127.0.0.1:56805',
    rewrite: path => path.replace(/^\/agent/, ''),
  },
}

if (macDevelopment && accountToken) {
  if (!cert || !key) throw new Error('The Mac Account proxy requires local HTTPS')
  proxy[accountRoutes] = {
    target: 'http://127.0.0.1:56802',
    configure(server) {
      server.on('proxyReq', (outgoing, request) => {
        outgoing.setHeader('x-psi-proxy-token', accountToken)
        outgoing.setHeader('x-psi-client-ip', request.socket.remoteAddress ?? '127.0.0.1')
      })
    },
  }
}

export default defineConfig({
  plugins: [vue()],
  server: macDevelopment ? {
    https: cert && key ? { cert: readFileSync(cert), key: readFileSync(key) } : undefined,
    proxy,
  } : undefined,
})
