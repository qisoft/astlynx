import { bus } from './bus'
import { now } from './clock'
import { db } from './db'
import type { Inventory } from './inventory'
import { charge, refund } from './payments'
import { lineTotal } from './pricing'

export interface OrderLine {
  sku: string
  quantity: number
}

export interface Order {
  id: string
  customer: string
  lines: OrderLine[]
}

export function validateOrder(order: Order): void {
  if (!order.lines.length) throw new Error('order has no lines')
  for (const line of order.lines) {
    if (!Number.isInteger(line.quantity) || line.quantity < 1) {
      throw new Error(`bad quantity for ${line.sku}`)
    }
  }
}

async function storeDraft(order: Order, total: number): Promise<void> {
  await db.insert('orders', {
    id: order.id,
    customer: order.customer,
    total,
    status: 'draft',
    createdAt: now(),
  })
}

/** Creates the order, charges the customer and announces the sale. */
export async function submitOrder(order: Order): Promise<string> {
  validateOrder(order)
  const total = lineTotal(order.lines)
  await storeDraft(order, total)
  bus.emit('order.submitted', { id: order.id, total })
  const receipt = await charge(order.id, total)
  await db.update('orders', order.id, { status: 'paid', chargeId: receipt.id })
  bus.emit('order.paid', { id: order.id })
  return receipt.id
}

export async function reserveLines(order: Order, inventory: Inventory): Promise<void> {
  for (const line of order.lines) {
    await inventory.reserve(order.id, line.sku, line.quantity)
  }
}

/** Marks the order cancelled and returns the money. */
export async function cancelOrder(id: string): Promise<boolean> {
  const row = await db.find('orders', id)
  if (!row || row.status === 'cancelled') return false
  if (row.status === 'paid') await refund(id, row.total as number)
  await db.update('orders', id, { status: 'cancelled' })
  bus.emit('order.cancelled', { id })
  return true
}
