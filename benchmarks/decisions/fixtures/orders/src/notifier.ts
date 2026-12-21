import { bus } from './bus'
import { postJson } from './http'

export interface Notifier {
  send(to: string, text: string): Promise<void>
}

export class EmailNotifier implements Notifier {
  async send(to: string, text: string): Promise<void> {
    await postJson('/mail', { to, text })
  }
}

/** Keeps messages in memory for previews. */
export class PreviewNotifier implements Notifier {
  readonly sent: string[] = []
  async send(to: string, text: string): Promise<void> {
    this.sent.push(`${to}: ${text}`)
  }
}

export function connectReceipts(notifier: Notifier, lookup: (id: string) => string): () => void {
  return bus.on('order.paid', (payload) => {
    const { id } = payload as { id: string }
    void notifier.send(lookup(id), `Order ${id} is paid`)
  })
}
