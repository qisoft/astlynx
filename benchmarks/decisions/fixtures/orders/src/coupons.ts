import { addDays, isExpired, now, startOfDay } from './clock'
import { nextId } from './ids'

export interface Coupon {
  code: string
  validFrom: number
  validUntil: number
}

/** The code is unique per call. */
export function issueCoupon(days: number, from = now()): Coupon {
  const validFrom = startOfDay(from)
  return { code: nextId('coupon'), validFrom, validUntil: addDays(validFrom, days) }
}

/** Calendar window a campaign covers. */
export function campaignWindow(from: number, days: number): [number, number] {
  const start = startOfDay(from)
  return [start, addDays(start, days)]
}

export function redeemable(coupon: Coupon, at?: number): boolean {
  return !isExpired(coupon.validUntil, at) && coupon.validFrom <= (at ?? now())
}
