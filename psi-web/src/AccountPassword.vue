<script setup lang="ts">
import { ref } from 'vue'
import { issuers } from './config'
const props = defineProps<{ reset: boolean }>()
const ticket = ref('')
const password = ref('')
const confirmation = ref('')
const error = ref('')
const pending = ref(false)
const complete = ref(false)

async function submit(): Promise<void> {
  if (pending.value || complete.value) return
  if (!ticket.value.trim() || password.value !== confirmation.value) {
    error.value = '请输入一次性票据，并确认两次输入的密码一致。'
    return
  }
  pending.value = true
  error.value = ''
  try {
    const endpoint = new URL(props.reset ? '/password/reset/complete' : '/activation/complete', issuers.account)
    const response = await fetch(endpoint, {
      method: 'POST', headers: { 'Content-Type':'application/json' },
      credentials: 'omit', cache: 'no-store', redirect: 'error', signal: AbortSignal.timeout(15_000),
      body: JSON.stringify({ ticket: ticket.value.trim(), new_password: password.value }),
    })
    const reply = response.ok ? undefined : await response.json().catch(() => undefined)
    if (!response.ok) {
      error.value = reply?.code === 'PASSWORD_POLICY' ? '密码未通过安全校验，请换一组密码。'
        : response.status >= 500 ? '账号服务暂不可用，请稍后重试。' : '一次性票据无效或已过期。'
      return
    }
    password.value = ''
    confirmation.value = ''
    ticket.value = ''
    complete.value = true
  }
  catch { error.value = '暂时无法连接账号服务，请重试。' }
  finally { pending.value = false }
}
</script>

<template>
  <main class="welcome account-password">
    <h1>{{ reset ? '重置账号密码' : '激活账号' }}</h1>
    <template v-if="complete">
      <p role="status">{{ reset ? '密码已重置。' : '账号已激活。' }}</p>
      <a href="/" class="primary">返回工作台登录</a>
    </template>
    <form v-else @submit.prevent="submit">
      <label class="form-label">一次性票据<input v-model="ticket" type="password" autocomplete="off" required></label>
      <label class="form-label">新密码<input v-model="password" type="password" autocomplete="new-password" minlength="12" maxlength="128" required></label>
      <label class="form-label">确认新密码<input v-model="confirmation" type="password" autocomplete="new-password" required></label>
      <p v-if="error" role="alert" class="notice notice-danger">{{ error }}</p>
      <button class="primary" type="submit" :disabled="pending">{{ pending ? '正在保存…' : '保存密码' }}</button>
    </form>
  </main>
</template>

<style scoped>
.account-password form { display: grid; gap: 12px; margin-top: 16px; }
.account-password button { justify-self: start; }
</style>
