export class HttpError extends Error {
  constructor(
    readonly status: number,
    url: string,
  ) {
    super(`${status} from ${url}`)
    this.name = 'HttpError'
  }
}

const BASE = 'https://payments.internal'

function headersFor(key: string | undefined): Record<string, string> {
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  if (key) headers['idempotency-key'] = key
  return headers
}

/** Sends JSON and parses the reply. Any status outside 2xx rejects. */
export async function postJson<T>(path: string, body: unknown, key?: string): Promise<T> {
  const url = BASE + path
  const response = await fetch(url, {
    method: 'POST',
    headers: headersFor(key),
    body: JSON.stringify(body),
  })
  if (!response.ok) throw new HttpError(response.status, url)
  return (await response.json()) as T
}

export async function getJson<T>(path: string): Promise<T> {
  const url = BASE + path
  const response = await fetch(url)
  if (!response.ok) throw new HttpError(response.status, url)
  return (await response.json()) as T
}
