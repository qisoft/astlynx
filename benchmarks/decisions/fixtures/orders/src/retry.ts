export interface RetryOptions {
  attempts: number
  delay?: number
  onFailure?: (error: unknown, attempt: number) => void
}

const pause = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms))

/** Runs the operation until it resolves, at most `attempts` times. Rejects with the last error. */
export async function retry<T>(operation: () => Promise<T>, options: RetryOptions): Promise<T> {
  const { attempts, delay = 0, onFailure } = options
  let last: unknown
  for (let attempt = 1; attempt <= attempts; attempt++) {
    try {
      return await operation()
    } catch (error) {
      last = error
      onFailure?.(error, attempt)
      if (delay > 0 && attempt < attempts) await pause(delay)
    }
  }
  throw last
}
