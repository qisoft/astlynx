const PRICES: Readonly<Record<string, number>> = { pen: 200, book: 1500, lamp: 4200 }
const VAT = 0.2
const BULK_QUANTITY = 10
const BULK_DISCOUNT = 0.05

let surcharge = 0

const quotes = new Map<string, number>()

function basePrice(sku: string): number {
  const price = PRICES[sku]
  if (price === undefined) throw new Error(`unknown sku ${sku}`)
  return price
}

function bulkFactor(quantity: number): number {
  return quantity >= BULK_QUANTITY ? 1 - BULK_DISCOUNT : 1
}

/** Net price in cents before tax. */
export function netPrice(sku: string, quantity: number): number {
  return Math.round(basePrice(sku) * quantity * bulkFactor(quantity))
}

/** Customer price in cents. */
export function priceFor(sku: string, quantity: number): number {
  const net = netPrice(sku, quantity)
  return Math.round(net * (1 + VAT)) + surcharge
}

/** Same as priceFor, computed once per line. */
export function quote(sku: string, quantity: number): number {
  const key = `${sku}:${quantity}`
  const known = quotes.get(key)
  if (known !== undefined) return known
  const price = priceFor(sku, quantity)
  quotes.set(key, price)
  return price
}

/** Fuel surcharge in cents. Operations changes it during the day. */
export function applySurcharge(cents: number): void {
  surcharge = cents
}

export function forgetQuotes(): void {
  quotes.clear()
}

export function lineTotal(lines: ReadonlyArray<{ sku: string; quantity: number }>): number {
  return lines.reduce((sum, line) => sum + quote(line.sku, line.quantity), 0)
}
