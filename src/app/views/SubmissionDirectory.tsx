import { useRef, useState } from "react";
import { readEditorCsv } from "../../services/submissionCsv";
import { submissionApi, type SubmissionEditor } from "../../services/submission";
import { useI18n } from "../i18n";
import { errorCode } from "../../services/managerApi";
import "./submissionRecords.css";

const blank: SubmissionEditor = { id: null, name: "", email: "", platform: "", section: "", note: "" };
const keys = ["name", "email", "platform", "section", "note"] as const;

export function SubmissionDirectory({ editors, onRefresh }: { editors: SubmissionEditor[]; onRefresh: () => Promise<void> }) {
  const zh = useI18n().lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const labels = { name: t("编辑姓名", "Editor name"), email: t("邮箱", "Email"), platform: t("平台", "Platform"), section: t("栏目", "Section"), note: t("备注", "Notes") };
  const [query, setQuery] = useState("");
  const [form, setForm] = useState<SubmissionEditor | null>(null);
  const [removeId, setRemoveId] = useState<number | null>(null);
  const [pending, setPending] = useState<SubmissionEditor[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const shown = editors.filter((e) => keys.some((k) => e[k].toLowerCase().includes(query.trim().toLowerCase())));
  const run = async (work: () => Promise<void>, failure: string) => {
    setBusy(true); setMessage("");
    try { await work(); } catch { setMessage(failure); } finally { setBusy(false); }
  };
  const update = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!form || busy) return;
    await run(async () => {
      await submissionApi.saveEditor(form); setForm(null); await onRefresh();
      setMessage(t("编辑已保存。", "Editor saved."));
    }, t("保存失败，请检查姓名、邮箱以及是否有重复地址。", "Could not save. Check the name, email and duplicate addresses."));
  };
  const preview = (items: SubmissionEditor[]) => {
    const emails = new Set(editors.map((e) => e.email.trim().toLowerCase()));
    const fresh = items.filter((e) => {
      const address = e.email.trim().toLowerCase();
      if (!e.name.trim() || !/^[^\s@,;<>]+@[^\s@,;<>]+\.[^\s@,;<>]+$/.test(address) || emails.has(address)) return false;
      emails.add(address); return true;
    });
    setPending(fresh.length ? fresh : null);
    const skipped = items.length - fresh.length;
    setMessage(zh ? "可导入 " + fresh.length + " 位编辑，已略过 " + skipped + " 条重复或不完整的记录。" : fresh.length + " available, " + skipped + " duplicate or incomplete records skipped.");
  };
  return <section className="sub-records">
    <div className="sub-record-toolbar">
      <input className="input" type="search" aria-label={t("搜索编辑", "Search editors")} placeholder={t("按姓名、邮箱或平台搜索", "Search by name, email or platform")} value={query} onChange={(e) => setQuery(e.target.value)} />
      <button className="btn primary" disabled={busy} onClick={() => { setForm({ ...blank }); setPending(null); setMessage(""); }}>{t("添加编辑", "Add editor")}</button>
      <button className="btn ghost" disabled={busy} onClick={() => file.current?.click()}>{t("导入 CSV", "Import CSV")}</button>
      <input type="file" ref={file} hidden accept=".csv,text/csv" aria-label={t("编辑名录 CSV", "Editor CSV")} onChange={(e) => {
        const selected = e.target.files?.[0]; e.target.value = ""; if (!selected) return;
        setPending(null);
        void run(async () => {
          if (selected.size > 4 * 1024 * 1024) throw new Error();
          preview(readEditorCsv(await selected.text()));
        }, t("请选择 4 MiB 以内的 UTF-8 CSV，表头须包含「姓名」和「邮箱」。", "Choose a UTF-8 CSV under 4 MiB with name and email headers."));
      }} />
      <button className="btn ghost" disabled={busy} onClick={() => { setPending(null); void run(async () => {
        try { preview(await submissionApi.platformEditors()); }
        catch (cause) {
          if (errorCode(cause) !== "orange_signed_out") throw cause;
          setMessage(t("请在「API 配置」登录平台账户后再导入。", "Sign in under API configuration before importing the directory."));
        }
      }, t("平台名录读取失败，请检查网络和账号权限后重试。", "Could not load the directory. Check your connection and account permissions.")); }}>
        {t("导入平台可直投名录", "Import platform email directory")}
      </button>
    </div>
    {message && <p className="sub-notice" role="status">{message}</p>}
    {pending && <div className="sub-record-card"><h3>{t("导入预览", "Import preview")}</h3>
      <p>{pending.slice(0, 5).map((e) => e.name + " <" + e.email + ">").join(" · ")}{pending.length > 5 ? " …" : ""}</p>
      <div className="sub-row-actions"><button className="btn primary" disabled={busy} onClick={() => void run(async () => {
        const { added, duplicates } = await submissionApi.importEditors(pending);
        setPending(null); await onRefresh();
        setMessage(zh ? "已导入 " + added + " 位编辑，跳过重复 " + duplicates + " 条。" : added + " imported, " + duplicates + " duplicates skipped.");
      }, t("导入失败，请检查数据后重试。", "Import failed. Check the data and try again."))}>{t("确认导入", "Confirm import")} ({pending.length})</button>
      <button className="btn ghost" disabled={busy} onClick={() => setPending(null)}>{t("取消", "Cancel")}</button></div>
    </div>}
    {form && <form className="sub-record-card sub-editor-form" onSubmit={(e) => void update(e)}>
      <h3>{form.id == null ? t("添加编辑", "Add editor") : t("编辑联系人", "Edit contact")}</h3>
      {keys.map((k) => <label key={k}>{labels[k]}<input className="input" required={k === "name" || k === "email"}
        type={k === "email" ? "email" : "text"} value={form[k]} disabled={busy} onChange={(e) => setForm({ ...form, [k]: e.target.value })} /></label>)}
      <div className="sub-row-actions"><button className="btn primary" type="submit" disabled={busy}>{t("保存编辑", "Save editor")}</button>
      <button className="btn ghost" type="button" disabled={busy} onClick={() => setForm(null)}>{t("取消", "Cancel")}</button></div>
    </form>}
    {!shown.length && <p className="sub-muted">{editors.length ? t("没有匹配的编辑。", "No editors match your search.") : t("本机名录为空。添加一位编辑，或导入已有名录。", "Add an editor or import a directory to get started.")}</p>}
    <ul className="sub-record-list">{shown.map((e) => <li key={e.id} className="sub-record-card">
      <div className="sub-record-top"><div><strong>{e.name}</strong><p>{e.email}</p></div>
      <div className="sub-row-actions">
        <button className="mini-action" disabled={busy} onClick={() => { setForm({ ...e }); setRemoveId(null); }}>{t("编辑", "Edit")}</button>
        <button className="mini-action" disabled={busy} onClick={() => setRemoveId(e.id)}>{t("删除", "Delete")}</button>
      </div></div>
      {(e.platform || e.section || e.note) && <p className="sub-muted">{[e.platform,e.section,e.note].filter(Boolean).join(" · ")}</p>}
      {removeId !== null && removeId === e.id && <div className="sub-row-actions"><span>{t("从本机名录删除此编辑？", "Remove this editor from the local directory?")}</span>
        <button className="mini-action" disabled={busy} onClick={() => void run(async () => {
          await submissionApi.deleteEditor(removeId); setRemoveId(null); if (form?.id === e.id) setForm(null); await onRefresh();
        }, t("删除失败，请重试。", "Could not delete the editor."))}>{t("确认删除", "Confirm delete")}</button>
        <button className="mini-action" disabled={busy} onClick={() => setRemoveId(null)}>{t("取消", "Cancel")}</button>
      </div>}
    </li>)}</ul>
  </section>;
}
