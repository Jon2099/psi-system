import { generateRandomState } from 'oauth4webapi'

export function newIdempotencyKey(): string {
  return crypto.randomUUID?.() ?? generateRandomState()
}
