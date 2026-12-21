import { bus } from './bus'
import { db } from './db'
import { refund } from './payments'

export interface RefundResult {
  orderId: string
  amount: number
  reason: string
}

/** Refunds part of an order. */
export async function handleRefund(
  orderId: string,
  amount: number,
  reason = 'customer request',
): Promise<RefundResult> {
  await refund(orderId, amount)
  await db.insert('refunds', { id: `${orderId}:${amount}`, amount, reason })
  bus.emit('order.refunded', { orderId, amount, reason })
  return { orderId, amount, reason }
}
