type Listener = (payload: unknown) => void

const listeners = new Map<string, Set<Listener>>()

export const bus = {
  on(topic: string, listener: Listener): () => void {
    const group = listeners.get(topic) ?? new Set<Listener>()
    group.add(listener)
    listeners.set(topic, group)
    return () => {
      group.delete(listener)
    }
  },
  emit(topic: string, payload: unknown): void {
    for (const listener of listeners.get(topic) ?? []) listener(payload)
  },
}
