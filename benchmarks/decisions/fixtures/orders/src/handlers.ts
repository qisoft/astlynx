import { legacyAudit, recordAudit } from './audit'
import type { AuditEntry } from './audit'
import { cancelOrder } from './orders'
import { handleRefund } from './refunds'
import type { RefundResult } from './refunds'

type AuditSink = (entry: AuditEntry) => Promise<void>

/** Sinks are chosen by the deployment's configuration string. */
const sinks: Record<string, AuditSink> = {
  current: recordAudit,
  finance: legacyAudit,
}

export async function audit(targets: string, entry: AuditEntry): Promise<number> {
  let written = 0
  for (const name of targets.split(',')) {
    const sink = sinks[name.trim()]
    if (!sink) continue
    await sink(entry)
    written++
  }
  return written
}

type RefundCommand = (orderId: string, amount: number, reason?: string) => Promise<RefundResult>

const refundCommands: { refund: RefundCommand; goodwill: RefundCommand } = {
  refund: handleRefund,
  goodwill: (orderId, amount) => handleRefund(orderId, amount, 'goodwill'),
}

export function runRefund(
  command: keyof typeof refundCommands,
  orderId: string,
  amount: number,
): Promise<RefundResult> {
  return refundCommands[command](orderId, amount)
}

export async function closeAccount(orderIds: string[]): Promise<number> {
  let cancelled = 0
  for (const id of orderIds) if (await cancelOrder(id)) cancelled++
  return cancelled
}
