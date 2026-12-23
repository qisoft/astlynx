/** In-memory stand-in for the order database. Rows are copied on the way in and out. */
export interface Row {
  id: string
  [column: string]: unknown
}

const tables = new Map<string, Row[]>()

function table(name: string): Row[] {
  let rows = tables.get(name)
  if (!rows) {
    rows = []
    tables.set(name, rows)
  }
  return rows
}

export const db = {
  async insert(name: string, row: Row): Promise<void> {
    table(name).push({ ...row })
  },
  async find(name: string, id: string): Promise<Row | undefined> {
    const row = table(name).find((r) => r.id === id)
    return row && { ...row }
  },
  async select(name: string): Promise<Row[]> {
    return table(name).map((row) => ({ ...row }))
  },
  async update(name: string, id: string, patch: Partial<Row>): Promise<boolean> {
    const row = table(name).find((r) => r.id === id)
    if (!row) return false
    Object.assign(row, patch)
    return true
  },
  async delete(name: string, id: string): Promise<void> {
    const rows = table(name)
    const index = rows.findIndex((r) => r.id === id)
    if (index >= 0) rows.splice(index, 1)
  },
  /** Restores every table when the callback rejects. */
  async transaction<T>(work: () => Promise<T>): Promise<T> {
    const before = new Map([...tables].map(([k, rows]) => [k, rows.map((r) => ({ ...r }))]))
    try {
      return await work()
    } catch (error) {
      tables.clear()
      for (const [k, rows] of before) tables.set(k, rows)
      throw error
    }
  },
}

/** Test helper. Production code never clears tables. */
export function resetTables(): void {
  tables.clear()
}
