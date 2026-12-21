import { audit } from './handlers'
import { handleRefund as giveBack } from './refunds'

/** Refunds a damaged item and leaves a trace for the support team. */
export async function refundDamaged(agent: string, orderId: string, amount: number) {
  const result = await giveBack(orderId, amount, 'damaged')
  await audit('current', { actor: agent, action: 'refund', subject: orderId })
  return result
}

export async function refundAll(agent: string, orders: Array<{ id: string; total: number }>) {
  const results = []
  for (const order of orders) results.push(await giveBack(order.id, order.total))
  await audit('current,finance', { actor: agent, action: 'refund-all', subject: String(orders.length) })
  return results
}
