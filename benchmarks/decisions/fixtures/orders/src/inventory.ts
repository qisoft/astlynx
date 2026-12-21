import { db } from './db'

export class OutOfStock extends Error {
  constructor(readonly sku: string) {
    super(`out of stock: ${sku}`)
    this.name = 'OutOfStock'
  }
}

/** Tracks what can still be promised to customers. */
export class Inventory {
  #available = new Map<string, number>()
  #reservations = 0

  restock(sku: string, quantity: number): void {
    this.#available.set(sku, this.available(sku) + quantity)
  }

  available(sku: string): number {
    return this.#available.get(sku) ?? 0
  }

  get reservations(): number {
    return this.#reservations
  }

  async reserve(orderId: string, sku: string, quantity: number): Promise<void> {
    const left = this.available(sku)
    if (left < quantity) throw new OutOfStock(sku)
    await db.insert('reservations', { id: `${orderId}:${sku}`, sku, quantity })
    this.#available.set(sku, left - quantity)
    this.#reservations++
  }

  async release(orderId: string, sku: string): Promise<void> {
    const row = await db.find('reservations', `${orderId}:${sku}`)
    if (!row) return
    await db.delete('reservations', row.id)
    this.#available.set(sku, this.available(sku) + (row.quantity as number))
    this.#reservations--
  }
}
