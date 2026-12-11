import type { SubmissionDelivery } from "./submission";

export interface RecipientWarning {
  id: number;
  email: string;
  lastSubmission: number | null;
  invalidCount: number;
  blocked: boolean;
}

const normalizeTitle = (value: string) => value.trim().replace(/\s+/gu, " ").toLowerCase();
const normalizeEmail = (value: string) => value.trim().toLowerCase();

export function getRecipientWarnings(title: string, sender: string, recipients: [number, string][],
  history: SubmissionDelivery[], now = Date.now() / 1000): RecipientWarning[] {
  const selected = new Map(recipients.map(([id, email]) => [normalizeEmail(email), {
    id, email, lastSubmission: null, invalidCount: 0, blocked: false,
  } as RecipientWarning]));
  const cutoff = now - 30 * 86400;
  const work = normalizeTitle(title);
  for (const delivery of history) {
    const row = selected.get(normalizeEmail(delivery.recipientEmail));
    if (!row) continue;
    if (delivery.status === "sent" && work === normalizeTitle(delivery.title)) {
      // Older records only carry the time at which the message entered the queue.
      const at = delivery.acceptedAt ?? delivery.createdAt;
      if (at >= cutoff) row.lastSubmission = Math.max(row.lastSubmission ?? 0, at);
    }
    if (delivery.status !== "failed") continue;
    if (delivery.errorKind === "recipient_invalid") row.invalidCount++;
    if (delivery.errorKind === "recipient_blocked" && delivery.sender &&
        normalizeEmail(delivery.sender) === normalizeEmail(sender)) row.blocked = true;
  }
  return [...selected.values()].filter((row) => row.lastSubmission !== null || row.invalidCount >= 2 || row.blocked);
}
