const DAY = 24 * 60 * 60 * 1000

export function now(): number {
  return Date.now()
}

export function addDays(from: number, days: number): number {
  return from + days * DAY
}

/** Start of the UTC day that contains the given instant. */
export function startOfDay(at: number = now()): number {
  return at - (at % DAY)
}

export function isExpired(deadline: number, at: number = now()): boolean {
  return deadline <= at
}
