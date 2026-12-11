import { invoke } from "@tauri-apps/api/core";
import type { SubmissionAttachment } from "./submission";

export interface SubmissionSnapshot {
  batchId: string;
  sender: string;
  title: string;
  subject: string;
  body: string;
  attachments: SubmissionAttachment[];
}

export const submissionBatches = {
  snapshot: (batchId: string) => invoke<SubmissionSnapshot | null>("submission_batch_snapshot", { batchId }),
  pause: (batchId: string) => invoke<void>("submission_batch_pause", { batchId }),
  cancel: (batchId: string) => invoke<void>("submission_batch_cancel", { batchId }),
};
