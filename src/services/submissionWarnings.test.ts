import { describe, expect, it } from "vitest";
import type { SubmissionDelivery } from "./submission";
import { getRecipientWarnings } from "./submissionWarnings";

const day = 86400;
const now = 100 * day;
const targets: [number, string][] = [[1, "editor@example.test"], [2, "other@example.test"]];
const record: SubmissionDelivery = {
  id: 1, batchId: "old", draftId: null, title: "New    Book", subject: "Review",
  recipientName: "Editor", recipientEmail: "EDITOR@example.test", status: "sent", detail: "", createdAt: now - 40 * day,
  note: "", nextDate: "",
};
const check = (history: SubmissionDelivery[]) => getRecipientWarnings(" new book ", "author@example.test", targets, history, now);

describe("submission preview history", () => {
  it("uses the latest actual acceptance time and supports records predating acceptance timestamps", () => {
    expect(check([record, { ...record, createdAt: now - 30 * day }, { ...record, acceptedAt: now - day },
      { ...record, status: "uncertain", createdAt: now }, { ...record, title: "Other book", acceptedAt: now }]))
      .toEqual([{ id: 1, email: targets[0][1], lastSubmission: now - day, invalidCount: 0, blocked: false }]);
    expect(check([record])).toEqual([]);
  });
  it("only reports repeated invalid addresses or a confirmed block of this sender", () => {
    const invalid = { ...record, status: "failed", errorKind: "recipient_invalid" };
    const block = { ...record, status: "failed", errorKind: "recipient_blocked", sender: "other@example.test" };
    expect(check([invalid, block, { ...invalid, errorKind: "rejected", detail: "SMTP 550" }])).toEqual([]);
    expect(check([invalid, { ...invalid, id: 2 }, { ...block, sender: "AUTHOR@example.test" }])[0])
      .toMatchObject({ invalidCount: 2, blocked: true, lastSubmission: null });
  });
});
