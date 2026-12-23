import { startOfDay } from './clock'
import { db } from './db'

export interface DayTotal {
  day: number
  orders: number
  total: number
}

export class ReportStore {
  #reports: DayTotal[] = []

  save(report: DayTotal): void {
    this.#reports.push(report)
  }

  latest(): DayTotal | undefined {
    return this.#reports.at(-1)
  }
}

export class DraftStore {
  #drafts = new Map<string, string>()

  save(id: string, text: string): void {
    this.#drafts.set(id, text)
  }

  read(id: string): string | undefined {
    return this.#drafts.get(id)
  }
}

export async function dailyTotals(): Promise<DayTotal[]> {
  const days = new Map<number, DayTotal>()
  for (const row of await db.select('orders')) {
    const day = startOfDay(row.createdAt as number)
    const entry = days.get(day) ?? { day, orders: 0, total: 0 }
    entry.orders++
    entry.total += row.total as number
    days.set(day, entry)
  }
  return [...days.values()].sort((a, b) => a.day - b.day)
}

export function toCsv(totals: DayTotal[]): string {
  const lines = totals.map((t) => [new Date(t.day).toISOString().slice(0, 10), t.orders, t.total].join(','))
  return ['day,orders,total', ...lines].join('\n')
}
