import { useCallback, useEffect, useRef, useState } from "react";
import { submissionApi, type SubmissionDraft, type SubmissionFile } from "../../services/submission";
import { acquireNavLock } from "../navLock";

export function emptySubmissionDraft(): SubmissionDraft {
  return { id: null, revision: 0, updatedAt: 0, title: "", genre: "", penName: "", subject: "",
    body: "", authorIntro: "", novelIntro: "", recipientIds: [], attachments: [] };
}

export function useSubmissionDraft(onSaved: (draft: SubmissionDraft) => void) {
  const [draft, setDraft] = useState(emptySubmissionDraft);
  const current = useRef(draft);
  const dirty = useRef(false);
  const pendingFiles = useRef<SubmissionFile[]>([]);
  const [status, setStatus] = useState<"ready" | "unsaved" | "saving" | "saved" | "error">("ready");
  const [error, setError] = useState("");
  const queue = useRef(Promise.resolve());
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const alive = useRef(true);

  // Queue revisions so an autosave and an attachment import cannot overwrite one another.
  const save = useCallback((files: SubmissionFile[] = []) => {
    clearTimeout(timer.current);
    const task = queue.current.then(async () => {
      const snapshot = current.current;
      pendingFiles.current.push(...files);
      if (!dirty.current && !pendingFiles.current.length) return snapshot;
      if (alive.current) { setStatus("saving"); setError(""); }
      try {
        const saved = await submissionApi.saveDraft(snapshot, [...pendingFiles.current]);
        pendingFiles.current = [];
        const edited = snapshot !== current.current;
        const next = edited ? { ...current.current, id: saved.id, revision: saved.revision, updatedAt: saved.updatedAt,
          attachments: saved.attachments.filter((f) => !snapshot.attachments.some((old) => old.id === f.id) ||
            current.current.attachments.some((kept) => kept.id === f.id)) } : saved;
        current.current = next;
        dirty.current = edited;
        if (alive.current) { setDraft(next); setStatus(edited ? "unsaved" : "saved"); onSaved(saved); }
        return next;
      } catch (cause) {
        if (alive.current) {
          setStatus("error");
          setError(cause instanceof Error ? cause.message : String(cause));
        }
        throw cause;
      }
    });
    queue.current = task.then(() => undefined, () => undefined);
    return task;
  }, [onSaved]);

  const removePendingFile = async (file: SubmissionFile) => {
    pendingFiles.current = pendingFiles.current.filter((item) => item !== file);
    if (dirty.current || pendingFiles.current.length) {
      await save();
    } else {
      setError("");
      setStatus(current.current.id === null ? "ready" : "saved");
    }
  };

  const change = (patch: Partial<SubmissionDraft>) => {
    const next = { ...current.current, ...patch };
    current.current = next;
    dirty.current = true;
    setDraft(next);
    setStatus("unsaved");
    setError("");
    clearTimeout(timer.current);
    timer.current = setTimeout(() => { void save().catch(() => {}); }, 500);
  };

  const select = useCallback((next: SubmissionDraft) => {
    clearTimeout(timer.current);
    dirty.current = false;
    pendingFiles.current = [];
    current.current = next;
    setDraft(next);
    setStatus("ready");
    setError("");
  }, []);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      clearTimeout(timer.current);
      if (dirty.current || pendingFiles.current.length) void save().catch(() => {});
    };
  }, [save]);

  useEffect(() => {
    if (status === "unsaved" || status === "saving" || status === "error") return acquireNavLock();
  }, [status]);

  return { draft, current, pendingFiles: pendingFiles.current, removePendingFile, status, error, change, save, select };
}
