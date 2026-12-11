import { useState } from "react";
import { submissionApi, type SubmissionDelivery } from "../../services/submission";
import { useI18n } from "../i18n";
import "./submissionRecords.css";

export function SubmissionHistory({ deliveries, onRefresh, onRetryDraft }: {
  deliveries: SubmissionDelivery[]; onRefresh: () => Promise<void>; onRetryDraft: (deliveryId: number) => Promise<void>;
}) {
  const { lang } = useI18n();
  const zh = lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const labels: Record<string, string> = { sent: t("已投递", "Sent"), failed: t("投递失败", "Failed"),
    queued: t("待投递", "Queued"), sending: t("投递中", "Sending"), uncertain: t("结果待核实", "Unconfirmed"), cancelled: t("已取消", "Cancelled") };
  const [filter, setFilter] = useState("");
  const [q, setQ] = useState("");
  const [edit, setEdit] = useState<{ id: number; note: string; nextDate: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const filtered = deliveries.filter((d) => (!filter || d.status === filter) &&
    [d.title, d.subject, d.recipientEmail, d.recipientName, d.note].some((v) => v.toLowerCase().includes(q.trim().toLowerCase())));
  return <section className="sub-records">
    <div className="sub-record-toolbar"><input className="input" type="search" value={q} onChange={(e) => setQ(e.target.value)}
      aria-label={t("搜索投递记录", "Search deliveries")} placeholder={t("搜索稿件、编辑或邮箱", "Search manuscripts, editors or emails")} />
      <select className="input" aria-label={t("投递状态", "Delivery status")} value={filter} onChange={(e) => setFilter(e.target.value)}>
        <option value="">{t("全部状态", "All statuses")}</option>{Object.entries(labels).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
      </select>
      <button className="btn ghost" disabled={busy} onClick={async () => {
        setBusy(true); setNotice("");
        try { await onRefresh(); } catch { setNotice(t("刷新失败，请重试。", "Could not refresh.")); } finally { setBusy(false); }
      }}>{t("刷新", "Refresh")}</button>
    </div>
    {notice && <p role="status">{notice}</p>}
    {!filtered.length && <p className="sub-muted">{deliveries.length ? t("没有符合条件的投递记录。", "No matching deliveries.") :
      t("确认发送后，每位编辑的投递结果都会列在这里。", "Each recipient’s delivery status will appear here after you confirm a submission.")}</p>}
    <ul className="sub-record-list">{filtered.map((d) => <li key={d.id} className="sub-record-card">
      <div className="sub-record-top"><div><strong>{d.title}</strong><p>{d.recipientName} · {d.recipientEmail}</p></div>
        <strong className="sub-delivery-status" data-status={d.status}>{labels[d.status] ?? d.status}</strong></div>
      <p className="sub-muted">{d.subject} · {new Date(d.createdAt * 1000).toLocaleString(lang)}</p>
      {d.detail && <p>{d.detail}</p>}
      {(d.status === "failed" || d.status === "cancelled") && <button type="button" className="mini-action" disabled={busy} onClick={async () => {
        setBusy(true); setNotice("");
        try { await onRetryDraft(d.id); }
        catch { setNotice(t("无法创建重投稿，请核对原草稿和收件地址后新建草稿。", "Could not prepare a retry. Check the original draft and editor address before creating a new draft.")); }
        finally { setBusy(false); }
      }}>{t("为此收件人创建重投稿", "Prepare a new draft for this recipient")}</button>}
      {d.status === "uncertain" && <p>{t("SMTP 连接中断，邮件可能已经被接收。再次投递前请核对发件记录。", "The SMTP connection ended without confirmation. Check your mailbox before sending again.")}</p>}
      {edit?.id === d.id ? <form className="sub-editor-form" onSubmit={async (event) => {
        event.preventDefault(); if (busy) return; setBusy(true); setNotice("");
        try { await submissionApi.followUp(edit.id, edit.note, edit.nextDate); await onRefresh(); setEdit(null); }
        catch { setNotice(t("跟进记录保存失败，请重试。", "Could not save the follow-up.")); } finally { setBusy(false); }
      }}>
        <label>{t("跟进备注", "Follow-up notes")}<textarea className="input" value={edit.note} disabled={busy} onChange={(e) => setEdit({ ...edit, note: e.target.value })} /></label>
        <label>{t("下次跟进", "Next follow-up")}<input className="input" type="date" value={edit.nextDate} disabled={busy} onChange={(e) => setEdit({ ...edit, nextDate: e.target.value })} /></label>
        <div className="sub-row-actions"><button className="btn primary" disabled={busy}>{t("保存跟进", "Save follow-up")}</button>
          <button type="button" className="btn ghost" disabled={busy} onClick={() => setEdit(null)}>{t("取消", "Cancel")}</button></div>
      </form> : <>
        {d.note && <p>{d.note}</p>}{d.nextDate && <p>{t("下次跟进", "Next follow-up")} · {d.nextDate}</p>}
        <button className="mini-action" disabled={busy} onClick={() => setEdit({ id: d.id, note: d.note, nextDate: d.nextDate })}>{t("记录跟进", "Follow up")}</button>
      </>}
    </li>)}</ul>
  </section>;
}
