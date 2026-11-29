import type { Operation, Resource } from './operations'
import { displayLocalTime } from './format'
import { field, optional, reason } from './operations'

const accountStatus = {
  key: 'status', label: '状态', format: (value: unknown, row: Record<string, unknown>) =>
    value === 'disabled' ? '已停用' : row.activated_at ? '已激活' : '启用 · 激活状态见详情',
}
function ticket(purpose: 'activate' | 'reset'): Operation {
  const activation = purpose === 'activate'
  return {
    title: activation ? '签发激活票据' : '签发密码重置票据',
    capability: activation ? 'account.activation.issue' : 'account.password_reset.issue',
    visible: row => row.status === 'active' && !!row.activated_at !== activation,
    fields: activation ? [optional('reason', '签发说明', 'textarea')] : [reason],
    reveal: { key: 'ticket', label: activation ? '一次性激活票据' : '一次性重置票据' },
    request: ({ row, values }) => ({
      path: `accounts/${row?.sub}/${activation ? 'activation-tickets' : 'password-reset-tickets'}`,
      body: { expected_version: row?.version, reason: values.reason?.trim() || undefined, delivery: 'manual' },
    }),
  }
}
export const accountResources: Resource[] = [{
  title: '账号目录', path: 'accounts', label: 'login_name', id: 'sub', capability: 'account.directory.read',
  search: { key: 'login_name', label: '登录名' },
  columns: [{ key: 'login_name', label: '登录名' }, { key:'sub', label:'账号标识' }, accountStatus],
  detail: [{ key: 'login_name', label: '登录名' }, { key:'sub', label:'账号标识' }, accountStatus,
    { key: 'created_at', label: '创建时间', format: value => typeof value === 'string' ? displayLocalTime(value) : '—' }],
  create: { title: '新建账号', capability: 'account.create', fields: [field('login_name','登录名')],
    request: ({ values }) => ({ path: 'accounts', body: { login_name: values.login_name.trim() } }) },
  operations: [
    ticket('activate'), ticket('reset'),
    {
      title: '修改登录名', capability: 'account.login_name.write', method: 'PUT',
      fields: [{ ...field('login_name', '新登录名'), default: row => typeof row?.login_name === 'string' ? row.login_name : '' }, reason],
      request: ({ row, values }) => ({ path: `accounts/${row?.sub}/login-name`,
        body: { expected_version: row?.version, login_name: values.login_name.trim(), reason: values.reason.trim() } }),
    },
    ...(['active','disabled'] as const).map((status): Operation => ({
      title: status === 'disabled' ? '停用账号' : '启用账号', capability: 'account.status.write',
      visible: (row, access) => row.status !== status && row.sub !== access.member_id,
      method: 'PUT', fields: [reason],
      request: ({ row, values }) => ({ path: `accounts/${row?.sub}/status`,
        body: { expected_version: row?.version, status, reason: values.reason.trim() } }),
    })),
  ],
}]
