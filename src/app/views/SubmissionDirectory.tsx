import { useEffect, useRef, useState } from "react";
import { FileUp, RefreshCw, UserPlus } from "lucide-react";
import { readEditorCsv } from "../../services/submissionCsv";
import { submissionApi, type DirectoryPreview, type SubmissionEditor } from "../../services/submission";
import { useI18n } from "../i18n";
import { errorCode } from "../../services/managerApi";
import "./submissionRecords.css";
import "./submissionDirectory.css";

const blank: SubmissionEditor = { id: null, name: "", email: "", platform: "", section: "", category: "", audience: "", intakeMethod: "direct", note: "" };
const details = ["name", "email", "platform", "section", "category", "audience", "intakeMethod", "platformNote"] as const;
type Field = typeof details[number] | "note";
const pageSize = 40;

export function SubmissionDirectory({ editors, onRefresh }: { editors: SubmissionEditor[]; onRefresh: () => Promise<void> }) {
  const zh = useI18n().lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const labels: Record<Field, string> = { name: t("编辑姓名", "Editor name"), email: t("邮箱", "Email"), platform: t("平台", "Platform"),
    section: t("栏目", "Section"), category: t("题材", "Genre"), audience: t("频道", "Audience"), intakeMethod: t("收稿状态", "Intake"),
    note: t("私人备注", "Private note"), platformNote: t("平台备注", "Platform note") };
  const audience: Record<string, string> = { "": t("未标注", "Unspecified"), male: t("男频", "Male readership"), female: t("女频", "Female readership"), both: t("男女频均收", "Both") };
  const intake: Record<string, string> = { direct: t("可直接投稿", "Direct email"), contact_first: t("需先联系", "Contact first"), paused: t("暂停收稿", "Paused") };
  const kinds = { added: t("新增", "New"), updated: t("资料变更", "Updated"), missing: t("平台已移除", "Removed from platform"), conflict: t("邮箱冲突", "Email conflict"), invalid: t("资料不完整", "Incomplete data") };
  const value = (e: SubmissionEditor, key: Field) => {
    if (key === "intakeMethod") return intake[e.intakeMethod || "direct"] ?? e.intakeMethod;
    if (key === "audience") return audience[e.audience || ""] ?? e.audience;
    return e[key] || "—";
  };
  const [query, setQuery] = useState("");
  const [form, setForm] = useState<SubmissionEditor | null>(null);
  const [removeId, setRemoveId] = useState<number | null>(null);
  const [csv, setCsv] = useState<SubmissionEditor[]>([]);
  const [preview, setPreview] = useState<DirectoryPreview | null>(null);
  const [selected, setSelected] = useState<number[]>([]);
  const [page, setPage] = useState(0);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [needsRefresh, setNeedsRefresh] = useState(false);
  const file = useRef<HTMLInputElement>(null);
  const editorForm = useRef<HTMLFormElement>(null);
  const editing = !!form;
  useEffect(() => {
    if (!editing) return;
    editorForm.current?.querySelector<HTMLElement>("input:enabled, textarea:enabled")?.focus();
    editorForm.current?.scrollIntoView?.({block: "nearest"});
  }, [editing]);
  const shown = editors.filter((e) => [...details, "note" as const].some((k) => value(e,k)?.toLowerCase().includes(query.trim().toLowerCase())));
  const clearPreview = () => { setPreview(null); setSelected([]); setPage(0); };
  const edit = (editor: SubmissionEditor) => { setForm({ ...editor }); setCsv([]); clearPreview(); setRemoveId(null); setMessage(""); };
  const run = async (work: () => Promise<void>, failure: string) => {
    setBusy(true); setMessage("");
    try { await work(); } catch { setMessage(failure); } finally { setBusy(false); }
  };
  const refresh = async (success: string) => {
    try { await onRefresh(); setMessage(success); setNeedsRefresh(false); }
    catch { setMessage(success + " " + t("请刷新本机名录。", "Refresh the local directory.")); setNeedsRefresh(true); }
  };
  const update = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!form || busy) return;
    await run(async () => {
      await submissionApi.saveEditor(form); setForm(null);
      await refresh(t("编辑已保存。", "Editor saved."));
    }, t("保存失败，请核对姓名、邮箱及重复地址。", "Check the name, email and duplicate addresses."));
  };
  const previewCsv = (items: SubmissionEditor[]) => {
    const emails = new Set(editors.map((e) => e.email.trim().toLowerCase()));
    const fresh = items.filter((e) => {
      const address = e.email.trim().toLowerCase();
      if (!e.name.trim() || !/^[^\s@,;<>]+@[^\s@,;<>]+\.[^\s@,;<>]+$/.test(address) || emails.has(address)) return false;
      emails.add(address); return true;
    });
    setCsv(fresh);
    setMessage(zh ? "可导入 " + fresh.length + " 位私人编辑，已略过 " + (items.length - fresh.length) + " 条重复或不完整的记录。" :
      fresh.length + " personal contacts available, " + (items.length - fresh.length) + " duplicate or incomplete records skipped.");
  };
  const checkDirectory = () => void run(async () => {
    clearPreview(); setCsv([]);
    try { setPreview(await submissionApi.directoryPreview()); }
    catch (cause) {
      if (errorCode(cause) !== "orange_signed_out") throw cause;
      setMessage(t("请在「API 配置」登录平台账户后重新核对。", "Sign in under API configuration, then check again."));
    }
  }, t("名录核对失败，请检查网络和账号权限。", "Could not check the platform directory. Check your connection and account permissions."));
  const apply = (result: DirectoryPreview) => void run(async () => {
    try {
      const { applied } = await submissionApi.directoryApply(result.token, selected);
      clearPreview();
      await refresh(t("已核对名录，已应用 " + applied + " 项变更。", "Directory checked. Applied " + applied + " changes."));
    } catch (cause) {
      clearPreview();
      const detail = typeof cause === "object" && cause && "message" in cause && typeof cause.message === "string" ? cause.message : "";
      setMessage([detail, t("确认失败，请重新核对后选择。", "Confirmation failed. Check the platform directory again.")].filter(Boolean).join(" "));
    }
  }, t("名录更新失败。", "Directory update failed."));
  const sourceType = (e: SubmissionEditor) => e.sourceId != null ? t("平台名录", "Platform directory") : t("私人名录", "Personal directory");
  const formLocked = form?.sourceId != null;
  return <section className="sub-records sub-directory">
    <div className="sub-record-toolbar">
      <input className="input" type="search" aria-label={t("搜索编辑", "Search editors")} placeholder={t("按姓名、邮箱、平台或题材搜索", "Search by name, email, platform or genre")} value={query} onChange={(e) => setQuery(e.target.value)} />
      <button className="btn primary" disabled={busy || !!form} onClick={() => edit(blank)}><UserPlus aria-hidden="true" />{t("添加编辑", "Add editor")}</button>
      <button className="btn ghost" disabled={busy || !!form} onClick={() => file.current?.click()}><FileUp aria-hidden="true" />{t("导入 CSV", "Import CSV")}</button>
      <input type="file" ref={file} hidden accept=".csv,text/csv" aria-label={t("编辑名录 CSV", "Editor CSV")} onChange={(e) => {
        const selectedFile = e.target.files?.[0]; e.target.value = ""; if (!selectedFile) return;
        setCsv([]); clearPreview();
        void run(async () => {
          if (selectedFile.size > 4 * 1024 * 1024) throw new Error();
          previewCsv(readEditorCsv(await selectedFile.text()));
        }, t("请选择 4 MiB 以内的 UTF-8 CSV。必填表头为「姓名、邮箱」，请核对频道和收稿状态。", "Use a UTF-8 CSV under 4 MiB with name and email headers. Check any audience and intake values."));
      }} />
      <button className="btn ghost" disabled={busy || !!form} onClick={checkDirectory}><RefreshCw aria-hidden="true" />{t("核对平台名录", "Check platform directory")}</button>
    </div>
    {busy && <small role="status">{t("正在处理…", "Working…")}</small>}
    {message && <p className="sub-notice" role="status">{message}</p>}
    {needsRefresh && <button className="mini-action" disabled={busy} onClick={() => void run(() => refresh(t("本机名录已刷新。", "Local directory refreshed.")), t("刷新失败。", "Refresh failed."))}>{t("刷新本机名录", "Refresh local directory")}</button>}
    {preview && <section className="sub-record-card sub-dir-preview" aria-label={t("平台变更预览", "Platform changes")}>
      <header><h3>{t("平台变更预览", "Platform changes")}</h3>
        <small>{new Date(preview.checkedAt * 1000).toLocaleString(zh ? "zh-CN" : "en")} · {t("无变化", "Unchanged")} {preview.unchanged} · {t("待核对", "For review")} {preview.changes.length}</small></header>
      {preview.changes.some((row) => row.kind === "added") && <button className="mini-action" disabled={busy} onClick={() => setSelected([...new Set([...selected, ...preview.changes.filter((row) => row.kind === "added").map((row) => row.sourceId)])])}>
        {t("勾选全部新增", "Select all new contacts")}</button>}
      <ul className="sub-dir-changes">{preview.changes.slice(page * pageSize, (page + 1) * pageSize).map(({ sourceId, kind, before, after }) => {
        const changed = details.filter((key) => before && value(before, key) !== value(after, key));
        return <li key={sourceId}><label><input type="checkbox" disabled={busy || kind === "conflict" || kind === "invalid"} checked={selected.includes(sourceId)}
          onChange={e => setSelected(e.target.checked ? [...selected, sourceId] : selected.filter((id) => id !== sourceId))} />
          <strong>{after.name || after.email}</strong> · {kinds[kind]}</label>
          {kind === "invalid" ? <p>{t("平台资料不完整，请先在平台核对。", "Check the incomplete information on the platform.")}</p> :
           kind === "conflict" ? <p>{after.email} · {t("邮箱地址重复，请核对联系人。", "Duplicate address. Review the contacts before importing.")}</p> :
           kind === "added" ? <p>{[after.email, after.platform, after.category, value(after, "audience"), value(after, "intakeMethod")].filter(Boolean).join(" · ")}</p> :
           <><p>{before?.email}</p>{changed.map((key) => <p key={key}>{key === "category" ? t("名录分类", "Directory category") : labels[key]} · {value(before!, key)} → {value(after, key)}</p>)}
             {kind === "missing" && <small>{t("确认后在本机标记为暂停收稿。", "Confirm to mark this contact as paused locally.")}</small>}</>}
        </li>;
      })}</ul>
      {preview.changes.length > pageSize && <div className="sub-row-actions"><button className="mini-action" disabled={page === 0 || busy} onClick={() => setPage(page - 1)}>{t("上一页", "Previous")}</button>
        <small>{page + 1} / {Math.ceil(preview.changes.length / pageSize)}</small><button className="mini-action" disabled={(page + 1) * pageSize >= preview.changes.length || busy} onClick={() => setPage(page + 1)}>{t("下一页", "Next")}</button></div>}
      <div className="sub-row-actions"><button className="btn primary" disabled={busy} onClick={() => apply(preview)}>{selected.length ? t("确认变更", "Apply changes") + " (" + selected.length + ")" : t("仅记录本次核对", "Record check only")}</button>
        <button className="btn ghost" disabled={busy} onClick={clearPreview}>{t("取消", "Cancel")}</button></div>
    </section>}
    {csv.length > 0 && <div className="sub-record-card"><h3>{t("CSV 导入预览", "CSV import preview")}</h3>
      <p>{csv.slice(0, 5).map((e) => e.name + " <" + e.email + ">").join(" · ")}{csv.length > 5 ? " …" : ""}</p>
      <div className="sub-row-actions"><button className="btn primary" disabled={busy} onClick={() => void run(async () => {
        const { added, duplicates } = await submissionApi.importEditors(csv);
        setCsv([]); await refresh(zh ? "已导入 " + added + " 位编辑，跳过重复 " + duplicates + " 条。" : added + " imported, " + duplicates + " duplicates skipped.");
      }, t("导入失败，请检查数据后重试。", "Import failed. Check the data and try again."))}>{t("确认导入", "Confirm import")} ({csv.length})</button>
      <button className="btn ghost" disabled={busy} onClick={() => setCsv([])}>{t("取消", "Cancel")}</button></div>
    </div>}
    {form && <form ref={editorForm} className="sub-record-card sub-editor-form" onSubmit={e => void update(e)}>
      <h3>{form.id == null ? t("添加编辑", "Add editor") : formLocked ? t("编辑私人备注", "Edit private note") : t("编辑联系人", "Edit contact")}</h3>
      {(["name", "email", "platform", "section", "category"] as const).map((k) => <label key={k}>{formLocked && k === "category" ? t("名录分类", "Directory category") : labels[k]}<input className="input" required={k === "name" || k === "email"}
        type={k === "email" ? "email" : "text"} value={form[k] || ""} disabled={busy || formLocked} onChange={e => setForm({ ...form, [k]: e.target.value })} /></label>)}
      <label>{labels.audience}<select className="input" value={form.audience === "unknown" ? "" : form.audience || ""} disabled={busy || formLocked} onChange={e => setForm({ ...form, audience: e.target.value })}>
        {Object.entries(audience).map(([k,label]) => <option key={k} value={k}>{label}</option>)}</select></label>
      <label>{labels.intakeMethod}<select className="input" value={form.intakeMethod || "direct"} disabled={busy || formLocked} onChange={e => setForm({ ...form, intakeMethod: e.target.value })}>
        {Object.entries(intake).map(([k,label]) => <option key={k} value={k}>{label}</option>)}</select></label>
      <label>{labels.note}<textarea className="input" value={form.note} disabled={busy} onChange={e => setForm({ ...form, note: e.target.value })} /></label>
      <div className="sub-row-actions"><button className="btn primary" type="submit" disabled={busy}>{t("保存编辑", "Save editor")}</button>
        <button className="btn ghost" type="button" disabled={busy} onClick={() => setForm(null)}>{t("取消", "Cancel")}</button></div>
    </form>}
    {query.trim() && <div className="sub-filter-summary"><span>{t("匹配编辑", "Matching editors")} · {shown.length} / {editors.length}</span>
      <button type="button" className="mini-action" onClick={() => setQuery("")}>{t("清除搜索", "Clear search")}</button></div>}
    {!shown.length && <p className="sub-muted">{editors.length ? t("没有匹配的编辑。", "No editors match your search.") : t("本机名录为空。添加一位编辑，或导入已有名录。", "Add an editor or import an existing directory.")}</p>}
    <ul className="sub-record-list">{shown.map((e) => <li key={e.id} className="sub-record-card">
      <div className="sub-record-top"><div><strong>{e.name}</strong><p>{e.email}</p></div>
        <div className="sub-row-actions">
          <button className="mini-action" disabled={busy || !!form} onClick={() => edit(e)}>{e.sourceId != null ? t("编辑备注", "Edit note") : t("编辑", "Edit")}</button>
          <button className="mini-action" disabled={busy || !!form} onClick={() => { setRemoveId(e.id); clearPreview(); setCsv([]); }}>{t("删除", "Delete")}</button>
        </div></div>
      <p className="sub-muted">{[sourceType(e), e.platform, e.section, e.sourceId != null && e.category ? t("名录分类", "Directory category") + " / " + e.category : e.category, value(e, "audience"), value(e, "intakeMethod")].filter(Boolean).join(" · ")}</p>
      {e.sourceId != null && <small>{t("上次核对", "Last checked")} · {e.checkedAt ? new Date(e.checkedAt * 1000).toLocaleString(zh ? "zh-CN" : "en") : t("尚无记录", "No record")}</small>}
      {e.platformNote && <p>{labels.platformNote} · {e.platformNote}</p>}{e.note && <p>{labels.note} · {e.note}</p>}
      {removeId !== null && removeId === e.id && <div className="sub-row-actions"><span>{t("从本机名录删除此编辑？", "Remove this editor from the local directory?")}</span>
        <button className="mini-action" disabled={busy} onClick={() => void run(async () => {
          await submissionApi.deleteEditor(removeId); setRemoveId(null); await refresh(t("已从本机名录移除。", "Removed locally."));
        }, t("删除失败，请重试。", "Could not delete the editor."))}>{t("确认删除", "Confirm delete")}</button>
        <button className="mini-action" disabled={busy} onClick={() => setRemoveId(null)}>{t("取消", "Cancel")}</button></div>}
    </li>)}</ul>
  </section>;
}
