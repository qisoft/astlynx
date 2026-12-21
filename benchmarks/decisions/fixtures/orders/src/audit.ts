import { db } from './db'
import { now } from './clock'
import { nextId } from './ids'

export interface AuditEntry {
  actor: string
  action: string
  subject: string
}

/** Current audit format. */
export async function recordAudit(entry: AuditEntry): Promise<void> {
  await db.insert('audit', { id: nextId('audit'), at: now(), ...entry })
}

/** Pre-2024 format. Finance still imports the flat file. */
export async function legacyAudit(entry: AuditEntry): Promise<void> {
  await db.insert('audit_v1', { id: nextId('legacy'), line: legacyLine(entry) })
}

export function legacyLine(entry: AuditEntry): string {
  return [entry.actor, entry.action, entry.subject].join(';')
}

/** Older still. */
export function legacyLineV0(entry: AuditEntry): string {
  return `${entry.actor}|${entry.action}`
}
