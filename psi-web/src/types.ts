export type Domain = 'psi' | 'finance' | 'account'

export interface Organization {
  org_id: string
  member_id: string
  name?: string
}

export interface Workspace {
  id: string
  name: string
  domains: Domain[]
}

export interface Page<T> {
  items: T[]
  next_cursor: string | null
  read_at: string
}

export interface Access {
  member_id?: string
  org_id: string
  roles: string[]
  capabilities: string[]
  warehouse_ids?: string[]
  field_access: { cost?: boolean }
}

export interface Item {
  id: string
  code: string
  name: string
}

export interface Bucket {
  bucket_id: string
  warehouse_id: string
  sku_id: string
  sku_code?: string
  sku_name: string
  base_unit: string
  tracking_mode: 'quantity' | 'lot' | 'serial'
  quality: 'qualified' | 'pending' | 'quarantined'
  on_hand: string
  reserved: string
  available_qty: string
  frozen: boolean
  lot_id?: string
  internal_no?: string
  serial_id?: string
  serial_no?: string
  recall_status?: 'clear' | 'blocked'
  expires_on?: string
  date_verified_at?: string
  remaining_days?: number
  value_minor?: string
}

export interface Trace {
  items: Record<string, string>[]
  next_cursor: string | null
  lot?: { supplier_lot_no?: string, produced_on?: string, expires_on?: string, date_verified_at?: string }
}

export interface Credential {
  accessToken: string
  grantId: string
  subject: string
  sessionId: string
  authorizationGeneration: string
  expiresAt: number
  loginName?: string
  canRenew?: () => boolean
  renew?: (signal: AbortSignal, rejectedToken?: string) => Promise<void>
}
