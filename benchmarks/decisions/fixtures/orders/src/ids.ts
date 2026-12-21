let sequence = 0

/** Unique per call. Never derive business keys from it. */
export function nextId(prefix: string): string {
  sequence += 1
  return `${prefix}-${sequence}-${Math.random().toString(36).slice(2, 8)}`
}

/** Same input, same key. */
export function stableKey(...parts: string[]): string {
  return parts.map((part) => encodeURIComponent(part)).join(':')
}
