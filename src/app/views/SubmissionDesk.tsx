import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { FileText, History, Mail, Paperclip, Plus, Save, Search, Send, Sparkles, SquarePen, Trash2, Undo2, Users, X } from "lucide-react";
import { submissionApi, type SubmissionDraft, type SubmissionFile, type SubmissionWorkspace } from "../../services/submission";
import { acquireNavLock } from "../navLock";
import { useI18n } from "../i18n";
import { SubmissionAi, mailAiSource } from "./SubmissionAi";
import { SubmissionDirectory } from "./SubmissionDirectory";
import { SubmissionHistory } from "./SubmissionHistory";
import { SubmissionMailbox } from "./SubmissionMailbox";
import { SubmissionProgress } from "./SubmissionProgress";
import { SubmissionPreview, type MailPreview } from "./SubmissionPreview";
import { SubmissionRecipientPicker } from "./SubmissionRecipientPicker";
import { getRecipientWarnings } from "../../services/submissionWarnings";
import { emptySubmissionDraft, useSubmissionDraft } from "./useSubmissionDraft";
import "./submissionDesk.css";

const sections = [["compose", SquarePen], ["directory", Users], ["history", History], ["mailbox", Mail]] as const;
type Section = typeof sections[number][0];
type Batch = { batchId: string; total: number };
type Recovery = { status: "checking" } | { status: "failed"; detail: string } | { status: "ready"; batch: Batch | null };
let deliveryState: { batch: Batch | null; error: string } = { batch: null, error: "" };
const batchListeners = new Set<() => void>();
const currentDelivery = () => deliveryState;
function subscribeBatch(listener: () => void) {
  batchListeners.add(listener);
  return () => { batchListeners.delete(listener); };
}
function publishBatch(batch: Batch | null, error = "") {
  deliveryState = { batch, error };
  batchListeners.forEach((listener) => listener());
}
const allowed = ".txt,.doc,.docx,.pdf,.epub,.png,.jpg,.jpeg,.webp";
const MiB = 1024 * 1024;
const initial: SubmissionWorkspace = { drafts: [], editors: [], deliveries: [] };

async function readFile(file: File): Promise<SubmissionFile> {
  const data = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = reader.onabort = () => reject(new Error(file.name));
    reader.readAsDataURL(file);
  });
  return { name: file.name, mime: file.type || "application/octet-stream", base64: data.slice(data.indexOf(",") + 1) };
}

// A repeated confirmation of the very same saved revision uses the same native send ledger.
async function batchId(draft: SubmissionDraft, recipients: [number, string][], sender: string) {
  const data = new TextEncoder().encode(JSON.stringify([draft.id, draft.revision, recipients, sender]));
  const bytes = new Uint8Array(await crypto.subtle.digest("SHA-256", data)).slice(0, 16);
  bytes[6] = (bytes[6] & 15) | 80;
  bytes[8] = (bytes[8] & 63) | 128;
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return [hex.slice(0,8), hex.slice(8,12), hex.slice(12,16), hex.slice(16,20), hex.slice(20)].join("-");
}

export function SubmissionDesk() {
  const zh = useI18n().lang.startsWith("zh");
  const tr = (chinese: string, english: string) => zh ? chinese : english;
  const labels = { compose: tr("写稿", "Compose"), directory: tr("编辑名录", "Editors"), history: tr("投递记录", "Deliveries"), mailbox: tr("发件邮箱", "Mailbox") };
  const [section, setSection] = useState<Section>("compose");
  const [workspace, setWorkspace] = useState<SubmissionWorkspace>(initial);
  const [historyError, setHistoryError] = useState("");
  const [ready, setReady] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const { batch: activeBatch, error: sendError } = useSyncExternalStore(subscribeBatch, currentDelivery);
  const [recovery, setRecovery] = useState<Recovery>({ status: "checking" });
  const [recoveryAttempt, setRecoveryAttempt] = useState(0);
  const batch = activeBatch ?? (recovery.status === "ready" ? recovery.batch : null);
  const mounted = useRef(false);
  const previousBatch = useRef(activeBatch);
  const inAction = useRef(false);
  const [preview, setPreview] = useState<MailPreview | null>(null);
  const previewRef = useRef(preview);
  previewRef.current = preview;
  const [discarding, setDiscarding] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [draftQuery, setDraftQuery] = useState("");
  const aiLauncher = useRef<HTMLButtonElement>(null);
  const restoreAiFocus = useRef(false);
  const [aiDraft,setAiDraft] = useState<SubmissionDraft | null>(null);
  const [aiUndo,setAiUndo] = useState<{id:number | null; key:"body" | "novelIntro"; original:string; replacement:string} | null>(null);
  const [picking, setPicking] = useState(false);
  useEffect(() => {
    if (aiDraft || !restoreAiFocus.current) return;
    restoreAiFocus.current = false;
    const quit = document.querySelector(".quit-scrim");
    if (!quit?.parentElement) {
      aiLauncher.current?.focus();
      return;
    }
    // Applying a suggestion can finish while native quit confirmation is open.
    // Return to the composer only after the higher-priority sheet has left.
    const observer = new MutationObserver(() => {
      if (document.querySelector(".quit-scrim")) return;
      observer.disconnect();
      aiLauncher.current?.focus();
    });
    observer.observe(quit.parentElement, {childList:true});
    return () => observer.disconnect();
  }, [aiDraft]);
  const titleInput = useRef<HTMLInputElement>(null);
  const focusNewTitle = useRef(false);
  const pickerButton = useRef<HTMLButtonElement>(null);
  const returnToPickerButton = useRef(false);
  useEffect(() => {
    if (!picking && returnToPickerButton.current) {
      returnToPickerButton.current = false;
      pickerButton.current?.focus();
    }
  }, [picking]);
  useEffect(() => {
    if (!busy && section === "compose" && focusNewTitle.current && titleInput.current) {
      focusNewTitle.current = false;
      titleInput.current.focus();
    }
  });
  const [openRevision, setOpenRevision] = useState(0);
  const onSaved = useCallback((saved: SubmissionDraft) => {
    setWorkspace((w) => ({ ...w, drafts: [saved, ...w.drafts.filter((d) => d.id !== saved.id)] }));
  }, []);
  const { draft, current, change, select, save, status, error: saveError, pendingFiles, removePendingFile } = useSubmissionDraft(onSaved);
  useEffect(() => {
    if (status !== "error") setDiscarding(false);
  }, [status]);
  const readWorkspace = useCallback(async () => {
    const data = await submissionApi.workspace();
    setHistoryError("");
    return data;
  }, []);
  const refreshWorkspace = useCallback(async () => { setWorkspace(await readWorkspace()); }, [readWorkspace]);
  const finished = useCallback(() => {
    setRecovery((old) => old.status === "ready" && old.batch ? { status: "ready", batch: null } : old);
    void refreshWorkspace().catch((cause) => { if (mounted.current) setError(String(cause)); });
  }, [refreshWorkspace]);
  useEffect(() => {
    if (previousBatch.current && !activeBatch) finished();
    previousBatch.current = activeBatch;
  }, [activeBatch, finished]);
  useEffect(() => {
    let active = true;
    mounted.current = true;
    void readWorkspace().then((data) => {
      if (!active) return;
      setWorkspace(data);
      select(data.drafts[0] ?? emptySubmissionDraft());
      setReady(true);
      setError("");
    }, (cause) => { if (active) setError(String(cause)); });
    return () => { active = false; mounted.current = false; };
  }, [openRevision, select, readWorkspace]);
  useEffect(() => {
    let live = true;
    const checkBatch = async () => {
      const owner = await invoke<string | null>("submission_active_batch");
      if (!live) return;
      setRecovery({ status: "ready", batch: owner && !deliveryState.batch ? { batchId: owner, total: 0 } : null });
      if (recoveryAttempt > 0) {
        try {
          const { deliveries } = await readWorkspace();
          if (live) setWorkspace((current) => ({ ...current, deliveries }));
        } catch (cause) { if (live) setHistoryError(String(cause)); }
      }
    };
    void checkBatch().catch((cause) => { if (live) setRecovery({ status: "failed", detail: String(cause) }); });
    return () => { live = false; };
  }, [recoveryAttempt, readWorkspace]);
  const act = async (work: () => Promise<void>) => {
    if (inAction.current) return;
    inAction.current = true;
    setBusy(true);
    setError("");
    const unlock = acquireNavLock();
    try { await work(); }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    finally { inAction.current = false; setBusy(false); unlock(); }
  };
  const navigate = (next: Section) => void act(async () => {
    if (ready) await save();
    const fresh = await readWorkspace();
    setWorkspace(fresh);
    if (next === "compose" && current.current.id !== null) {
      select(fresh.drafts.find((item) => item.id === current.current.id) ?? emptySubmissionDraft());
    }
    setAiDraft(null);
    setSection(next);
    setPicking(false);
    setPreview(null);
    setDeleting(false);
    setDiscarding(false);
  });
  const chooseDraft = (next: SubmissionDraft) => void act(async () => {
    await save();
    setAiDraft(null); setAiUndo(null);
    select(next);
    setPreview(null);
    setDeleting(false);
  });
  const startNewMail = () => void act(async () => {
    await save();
    setDraftQuery("");
    setAiDraft(null); setAiUndo(null);
    focusNewTitle.current = true;
    select(emptySubmissionDraft());
  });
  const addFiles = (values: File[]) => void act(async () => {
    if (draft.attachments.length + values.length > 8) throw new Error(tr("每份稿件最多 8 个附件。", "Limit each draft to 8 attachments."));
    const total = [...draft.attachments, ...values].reduce((sum, item) => sum + item.size, 0);
    if (values.some((f) => !f.size || f.size > 20 * MiB) || total > 40 * MiB)
      throw new Error(tr("附件不能为空，单个最大 20 MiB，合计最大 40 MiB。", "Use nonempty files up to 20 MiB each and 40 MiB total."));
    if (values.some((f) => !/\.(txt|docx?|pdf|epub|png|jpe?g|webp)$/i.test(f.name)))
      throw new Error(tr("支持 TXT、Word、PDF、EPUB、PNG、JPEG 和 WebP。", "Use TXT, Word, PDF, EPUB, PNG, JPEG or WebP files."));
    const files = await Promise.all(values.map(readFile)).catch(() => {
      throw new Error(tr("无法读取附件，请重新选择文件。", "Could not read the attachment. Select the file again."));
    });
    await save(files);
  });
  const autoSubject = draft.title.trim() ? [tr("投稿《", "Submission: ") + draft.title.trim() + (zh ? "》" : ""), draft.genre, draft.penName].filter(Boolean).join(" · ") : "";
  const preparePreview = async (saved: SubmissionDraft) => {
    const fresh = await readWorkspace();
    setWorkspace(fresh);
    const byId = new Map(fresh.editors.map((editor) => [editor.id, editor]));
    const permission = new Map(saved.contactApprovals);
    const recipients: [number, string][] = saved.recipientIds.map((id) => {
      const editor = byId.get(id);
      if (!editor) throw new Error(tr("编辑名录已变更，请重新选择收件人。", "The directory changed. Select your recipients again."));
      if (editor.intakeMethod === "paused")
        throw new Error(tr("已停收，请在「选择编辑」移除：", "Submissions paused. Remove this recipient in Choose editors: ") + editor.name);
      if (editor.intakeMethod === "contact_first" && permission.get(id) !== editor.email)
        throw new Error(tr("请先在「选择编辑」确认已取得这位编辑的同意：", "Confirm this editor’s permission in Choose editors: ") + editor.name);
      return [id, editor.email];
    });
    const mailbox = await invoke<{email: string} | null>("submission_mailbox_get");
    if (!mailbox?.email) throw new Error(tr("请先在「发件邮箱」中设置 SMTP 邮箱。", "Set up an SMTP account in Mailbox first."));
    setPreview({ draft: saved, recipients, sender: mailbox.email, batchId: await batchId(saved, recipients, mailbox.email),
      warnings: getRecipientWarnings(saved.title, mailbox.email, recipients, fresh.deliveries) });
  };
  const openPreview = () => void act(async () => {
    if (!draft.title.trim() || !draft.body.trim())
      throw new Error(tr("请先填写作品名和邮件正文。", "Enter a manuscript title and message first."));
    if (!draft.subject.trim()) change({ subject: autoSubject });
    await preparePreview(await save());
  });
  const excludeRecipients = (ids: number[]) => void act(async () => {
    setPreview(null);
    const removed = new Set(ids);
    change({ recipientIds: current.current.recipientIds.filter((id) => !removed.has(id)),
      contactApprovals: current.current.contactApprovals?.filter(([id]) => !removed.has(id)) });
    await preparePreview(await save());
  });
  const send = async () => {
    if (!preview?.recipients.length || deliveryState.batch || recovery.status !== "ready" || recovery.batch) return;
    setError("");
    publishBatch({ batchId: preview.batchId, total: preview.recipients.length });
    try {
      await invoke("submission_send", { draftId: preview.draft.id, revision: preview.draft.revision,
        batchId: preview.batchId, expectedRecipients: preview.recipients, expectedSender: preview.sender });
      if (mounted.current && previewRef.current === preview) { setPreview(null); setSection("history"); }
      publishBatch(null);
    } catch (cause) {
      publishBatch(null, cause instanceof Error ? cause.message : String(cause));
    }
  };
  const resume = async (id: string) => {
    if (deliveryState.batch || recovery.status !== "ready" || recovery.batch) return;
    publishBatch({ batchId: id, total: workspace.deliveries.filter((item) => item.batchId === id).length });
    try {
      await invoke("submission_batch_resume", { batchId: id });
      publishBatch(null);
    } catch (cause) { publishBatch(null, cause instanceof Error ? cause.message : String(cause)); }
  };
  const openPicker = () => void act(async () => {
    const saved = await save();
    const fresh = await readWorkspace();
    setWorkspace(fresh);
    const latest = fresh.drafts.find((item) => item.id === saved.id);
    if (latest && latest.revision !== saved.revision) select(latest);
    setPicking(true);
  });
  const closePicker = () => { returnToPickerButton.current = true; setPicking(false); };
  const confirmSelection = (ids: number[], confirmed: number[]) => {
    const approved = new Set(confirmed);
    const contactApprovals: [number, string][] = workspace.editors.flatMap((editor) =>
      editor.id !== null && editor.intakeMethod === "contact_first" && approved.has(editor.id) ? [[editor.id, editor.email]] : []);
    change({ recipientIds: ids, contactApprovals });
    closePicker();
  };
  const renderField = (key: "title" | "penName" | "genre" | "subject" | "authorIntro" | "novelIntro" | "body", label: string, multiline = false) =>
    <label className="sub-field" data-field={key}><span>{label}</span>{multiline ?
      <textarea rows={key === "body" ? 7 : 3} value={draft[key]} placeholder={key === "body" ? tr("编辑您好，", "Dear editor,") : undefined}
        onChange={(event) => change({ [key]: event.target.value })} /> :
      <input ref={key === "title" ? titleInput : undefined} value={draft[key]}
        placeholder={key === "subject" ? autoSubject || tr("根据作品名自动生成", "Generated from title") : undefined}
        onChange={(event) => change({ [key]: event.target.value })} />}</label>;
  const statuses = { ready: "", saving: tr("正在保存…", "Saving…"), unsaved: tr("待保存", "Unsaved"), saved: tr("已保存到本机", "Saved locally"), error: tr("保存失败", "Save failed") };
  const recipientNames = draft.recipientIds.slice(0, 2).map((id) =>
    workspace.editors.find((editor) => editor.id === id)?.name || tr("已移除的编辑", "Removed editor"));
  const draftTerm = draftQuery.trim().toLowerCase();
  const matchingDrafts = draftTerm ? workspace.drafts.filter((d) => [d.title, d.subject, d.penName, d.genre]
    .some((value) => value.toLowerCase().includes(draftTerm))) : workspace.drafts;
  return <section className="submission-desk">
    <header className="sub-desk-title">
      <h1 data-page-focus tabIndex={-1}>{tr("投稿工作台", "Submission desk")}</h1>
      <nav className="sub-sections" aria-label={tr("投稿功能", "Submission tools")}>{sections.map(([id, Glyph]) =>
        <button type="button" key={id} disabled={busy || !ready} aria-current={section === id ? "page" : undefined}
          onClick={() => navigate(id)}><Glyph aria-hidden="true" />{labels[id]}</button>)}</nav>
    </header>
    {(error || saveError) && <div className="banner err" role="alert">{error || saveError}</div>}
    {section === "history" && historyError && <div className="banner err" role="alert">{historyError}</div>}
    {recovery.status === "failed" && <div className="banner err" role="alert">
      {tr("读取投递状态失败", "Could not check delivery status")} · {recovery.detail}
      <button type="button" className="mini-action" onClick={() => {
        setRecovery({ status: "checking" });
        setRecoveryAttempt((attempt) => attempt + 1);
      }}>
        {tr("重新检查投递状态", "Retry delivery status")}</button></div>}
    {sendError && <div className="banner err" role="alert">{sendError}
      <button type="button" className="mini-action" onClick={() => publishBatch(null)}>{tr("关闭提示", "Dismiss")}</button></div>}
    {status === "error" && <div className="sub-actions">
      <button className="mini-action" type="button" onClick={() => void act(async () => { await save(); setDiscarding(false); })}>{tr("重试保存", "Retry save")}</button>
      <button className="mini-action" type="button" onClick={() => setDiscarding(true)}>{tr("放弃未保存的修改", "Discard unsaved changes")}</button>
      {discarding && <button className="btn ghost" type="button" onClick={() => {
        select(workspace.drafts.find((item) => item.id === current.current.id) ?? emptySubmissionDraft());
        setDiscarding(false);
        setError("");
      }}>{tr("确认放弃修改", "Confirm discard")}</button>}
    </div>}
    {batch && <SubmissionProgress key={"progress-" + batch.batchId} batchId={batch.batchId} total={batch.total} onFinished={activeBatch ? undefined : finished} />}
    {!ready ? error ? <button type="button" className="btn ghost" onClick={() => setOpenRevision((n) => n + 1)}>{tr("重新读取", "Reload")}</button> :
      <p role="status">{tr("正在读取本地稿件…", "Loading local manuscripts…")}</p> :
     section === "directory" ? <SubmissionDirectory editors={workspace.editors} onRefresh={refreshWorkspace} /> :
     section === "history" ? <SubmissionHistory deliveries={workspace.deliveries} onRefresh={refreshWorkspace}
       activeBatchId={batch?.batchId ?? null} canResume={recovery.status === "ready"} onResumeBatch={(id) => void resume(id)}
       onRetryBatch={(id, deliveryIds) => act(async () => {
         const retried = await submissionApi.retryBatchDraft(id, deliveryIds);
         select(retried); onSaved(retried); setSection("compose");
       })}
       onRetryDraft={(id) => act(async () => {
         const retried = await submissionApi.retryDraft(id);
         select(retried); onSaved(retried); setSection("compose");
       })} /> :
     section === "mailbox" ? <SubmissionMailbox /> :
     picking ? <SubmissionRecipientPicker editors={workspace.editors} deliveries={workspace.deliveries}
       selectedIds={draft.recipientIds} title={draft.title} genre={draft.genre}
       confirmedContactIds={(draft.contactApprovals ?? []).filter(([id, email]) =>
         workspace.editors.some((e) => e.id === id && e.email === email)).map(([id]) => id)}
       onConfirm={confirmSelection} onCancel={closePicker} onManage={() => navigate("directory")} /> :
     preview ? <SubmissionPreview key={"preview-" + preview.batchId} preview={preview} editors={workspace.editors}
       busy={busy} canSend={recovery.status === "ready"} sending={!!batch}
       onBack={() => setPreview(null)} onExclude={excludeRecipients} onSend={() => void send()} /> :
     <div className="sub-layout">
       <aside className="sub-drafts">
         <button type="button" className="btn ghost sub-new-mail" disabled={busy || !!batch || deleting || discarding} onClick={startNewMail}>
           <Plus aria-hidden="true" />{tr("新建邮件", "New email")}
         </button>
         <div className="sub-heading"><h2>{tr("本地草稿", "Local drafts")}</h2><small>{workspace.drafts.length}</small></div>
         {(workspace.drafts.length > 1 || draftQuery) && <label className="sub-draft-search"><Search aria-hidden="true" />
           <input type="search" aria-label={tr("搜索本地草稿", "Search local drafts")} placeholder={tr("搜索草稿", "Search drafts")}
             value={draftQuery} disabled={deleting} onChange={(event) => setDraftQuery(event.target.value)} /></label>}
         <div className="sub-draft-list">
           {workspace.drafts.length === 0 && <small>{tr("还没有保存的草稿", "No saved drafts yet")}</small>}
           {!!workspace.drafts.length && !matchingDrafts.length && <small>{tr("没有匹配的草稿", "No matching drafts")}</small>}
           {matchingDrafts.map((d) => <button type="button" key={d.id} aria-current={draft.id === d.id ? "true" : undefined}
             className="sub-draft-link" disabled={busy || deleting} onClick={() => { if (d.id !== current.current.id) chooseDraft(d); }}>
             <FileText aria-hidden="true" /><span><strong>{d.title || tr("未命名稿件", "Untitled manuscript")}</strong><small>
               {new Date(d.updatedAt * 1000).toLocaleDateString(zh ? "zh-CN" : "en", {month: "numeric", day: "numeric"})} · <span>{tr(`${d.recipientIds.length} 人`, `${d.recipientIds.length} recipients`)}</span>
             </small></span></button>)}
         </div>
         {draft.id !== null && (deleting || matchingDrafts.some(d => d.id === draft.id)) && <div className="sub-draft-management">
           {deleting ? <div className="sub-delete" role="group" aria-label={tr("确认删除草稿", "Confirm deletion")}>
             <p>{tr(`删除《${draft.title || "未命名稿件"}》和附件？`, `Delete “${draft.title || "Untitled manuscript"}” and its attachments?`)}</p>
             <button type="button" className="mini-action" disabled={busy} onClick={() => setDeleting(false)}>{tr("取消", "Cancel")}</button>
             <button type="button" className="mini-action" disabled={busy} onClick={() => void act(async () => {
               const latest = await save();
               if (latest.id === null) return;
               await submissionApi.deleteDraft(latest.id, latest.revision);
               select(emptySubmissionDraft()); setDeleting(false); await refreshWorkspace();
             })}>{tr("确认删除", "Confirm deletion")}</button>
           </div> : <button type="button" className="mini-action" disabled={busy} onClick={() => setDeleting(true)}><Trash2 aria-hidden="true" />{tr("删除草稿", "Delete draft")}</button>}
         </div>}
       </aside>
       <fieldset disabled={busy || deleting} className="sub-composer">
         <div className="sub-compose-toolbar">
           <div><h2>{tr("编辑稿件", "Compose manuscript")}</h2><small role="status">{statuses[status]}</small></div>
           <div className="sub-actions">
             <button type="button" ref={aiLauncher} className="btn ghost" onClick={() => void act(async () => setAiDraft(await save()))}><Sparkles aria-hidden="true" />{tr("AI 写作助手", "AI writing assistant")}</button>
             <button type="button" className="btn ghost" onClick={() => void act(async () => { await save(); })}><Save aria-hidden="true" />{tr("保存草稿", "Save draft")}</button>
             <button type="button" className="btn primary" onClick={openPreview}><Send aria-hidden="true" />{tr("预览投递", "Preview delivery")}</button>
           </div>
         </div>
         <div className="sub-compose-fields">
           <div className="sub-compose-main">
             <div className="sub-recipient-line">
               <div><span>{tr("收件人", "Recipients")}</span><strong>{recipientNames.length
                 ? recipientNames.join(zh ? "、" : ", ") + (draft.recipientIds.length > 2 ? "…" : "")
                 : tr("尚未选择编辑", "No editors selected")}</strong></div>
               <button type="button" ref={pickerButton} className="mini-action" onClick={openPicker}>
                 <Users aria-hidden="true" />{tr("选择编辑", "Choose editors")}{draft.recipientIds.length > 0 && <span> ({draft.recipientIds.length})</span>}
               </button>
             </div>
             <div className="sub-subject-line">
               {renderField("subject", tr("邮件主题", "Email subject"))}
               {draft.subject && <button type="button" className="linkbtn" title={tr("恢复自动主题", "Restore automatic subject")}
                 aria-label={tr("恢复自动主题", "Restore automatic subject")} onClick={() => change({subject: ""})}><Undo2 aria-hidden="true" /></button>}
             </div>
             {renderField("body", tr("邮件正文", "Email message"), true)}
             {aiUndo && aiUndo.id === draft.id && draft[aiUndo.key] === aiUndo.replacement &&
               <button type="button" className="mini-action sub-ai-undo" onClick={() => {
                 change({[aiUndo.key]:aiUndo.original}); setAiUndo(null);
               }}><Undo2 aria-hidden="true" />{tr("撤销采用 AI 内容","Undo AI edit")}</button>}
           </div>
           <div className="sub-compose-supplement">
             <h3>{tr("投稿资料", "Manuscript details")}</h3>
             {renderField("title", tr("作品名", "Manuscript title"))}
             <div className="sub-pair">{renderField("penName", tr("笔名", "Pen name"))}{renderField("genre", tr("题材", "Genre"))}</div>
             <details className="sub-meta"><summary>{tr("作者与作品介绍", "Author and manuscript introductions")}</summary>
               {renderField("authorIntro", tr("作者介绍", "Author introduction"), true)}
               {renderField("novelIntro", tr("作品简介", "Manuscript introduction"), true)}
               <button type="button" className="mini-action" disabled={!draft.authorIntro.trim() && !draft.novelIntro.trim()} onClick={() => change({
                 body: [draft.body, draft.authorIntro, draft.novelIntro].filter(Boolean).join("\n\n") })}>{tr("将介绍附到正文", "Append introductions to message")}</button>
             </details>
             <div className="sub-attachments"><div className="sub-heading"><h3>{tr("稿件附件", "Manuscript attachments")}</h3>
               <small>{draft.attachments.length} / 8 · {(draft.attachments.reduce((bytes, f) => bytes + f.size, 0) / MiB).toFixed(1)} / 40 MiB</small></div>
               <label className="sub-file-picker"><Paperclip aria-hidden="true" />{tr("添加附件", "Add attachments")}<input type="file" multiple accept={allowed} disabled={pendingFiles.length > 0 || draft.attachments.length >= 8}
                 onChange={(e) => { const files = Array.from(e.target.files ?? []); e.target.value = ""; if (files.length) addFiles(files); }} /></label>
               {draft.attachments.map((f) => <div key={f.id} className="sub-attachment"><span>{f.name}</span><small>{(f.size / MiB).toFixed(2)} MiB</small>
                 <button type="button" className="mini-action" title={tr("移除 ", "Remove ") + f.name} aria-label={tr("移除 ", "Remove ") + f.name} onClick={() => change({ attachments: draft.attachments.filter((a) => a.id !== f.id) })}><X aria-hidden="true" /></button></div>)}
               {status === "error" && pendingFiles.map((f, index) => <div key={index} className="sub-attachment"><span>{f.name}</span>
                 <small>{tr("待保存", "Unsaved")}</small><button type="button" className="mini-action"
                   aria-label={tr("移除待保存附件 ", "Remove unsaved attachment ") + f.name}
                   onClick={() => void act(() => removePendingFile(f))}><X/></button></div>)}
             </div>
           </div>
         </div>
       </fieldset>
     </div>}
    {aiDraft && aiDraft.id === draft.id && section === "compose" && <SubmissionAi source={mailAiSource(aiDraft)} onClose={() => { restoreAiFocus.current = true; setAiDraft(null); }}
      onApply={async (key,text) => {
        const expected = JSON.stringify(mailAiSource(aiDraft));
        if (aiDraft.id !== null) {
          const fresh = await readWorkspace();
          const latest = fresh.drafts.find(item => item.id === aiDraft.id);
          if (!latest || JSON.stringify(mailAiSource(latest)) !== expected || latest.revision !== aiDraft.revision) {
            setWorkspace(fresh);
            if (current.current === aiDraft) select(latest ?? emptySubmissionDraft());
            return false;
          }
        }
        if (!mounted.current || aiDraft.id !== current.current.id || JSON.stringify(mailAiSource(current.current)) !== expected) return false;
        setAiUndo({id:aiDraft.id, key, original:aiDraft[key], replacement:text});
        change({[key]:text});
        return true;
      }} />}
  </section>;
}
