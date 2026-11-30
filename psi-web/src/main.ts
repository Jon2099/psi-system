import { createApp } from 'vue'
import App from './App.vue'
import '@fontsource/ibm-plex-sans/latin-400.css'
import '@fontsource/ibm-plex-sans/latin-500.css'
import '@fontsource/ibm-plex-sans/latin-600.css'
import '@fontsource/ibm-plex-mono/latin-400.css'
import './style.css'
import './admin.css'

const root = document.getElementById('app')!
const canUseSecureRequests = window.isSecureContext && !!window.crypto?.subtle
  && typeof window.crypto.getRandomValues === 'function'
  && typeof window.AbortSignal?.any === 'function'
  && typeof window.AbortSignal.timeout === 'function'
  && typeof window.AbortSignal.prototype.throwIfAborted === 'function'

if (canUseSecureRequests) {
  createApp(App).mount(root)
}
else {
  const notice = document.createElement('p')
  notice.className = 'welcome notice'
  notice.textContent = '当前浏览器环境缺少安全登录或请求所需功能。请更新浏览器，并通过 HTTPS 打开工作台。'
  root.append(notice)
}
