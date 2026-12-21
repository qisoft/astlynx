import { getJson, postJson } from './http'
import { nextId, stableKey } from './ids'

export interface Charge {
  id: string
  amount: number
}

/** Takes money from the customer. */
export async function charge(orderId: string, amount: number): Promise<Charge> {
  if (amount <= 0) throw new RangeError('amount must be positive')
  return postJson<Charge>('/charges', { orderId, amount }, nextId('charge'))
}

/** Gives money back. The provider ignores a repeated key. */
export async function refund(orderId: string, amount: number): Promise<Charge> {
  return postJson<Charge>('/refunds', { orderId, amount }, stableKey('refund', orderId))
}

export async function findCharge(orderId: string): Promise<Charge | null> {
  const found = await getJson<Charge[]>(`/charges?order=${encodeURIComponent(orderId)}`)
  return found[0] ?? null
}
