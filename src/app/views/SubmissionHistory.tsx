import { useState } from "react";
import { submissionApi, type SubmissionDelivery } from "../../services/submission";
import { submissionBatches, type SubmissionSnapshot } from "../../services/submissionBatches";
import { useI18n } from "../i18n";
import "./submissionRecords.css";

type Translate = (cn: string, en: string) => string;
interface Actions {
  onRefresh: () => Promise<void>;
  onRetryDraft: (deliveryId: number) => Promise<void>;
  onRetryBatch: (batchId: string, ids: number[]) => Promise<void>;
  onResumeBatch: (batchId: string) => void;
  activeBatchId: string | null;
  canResume: boolean;
}

function localDate(date: Date) {
  return [date.getFullYear(), String(date.getMonth() + 1).padStart(2, "0"), String(date.getDate()).padStart(2, "0")].join("-");
}

function labels(t: Translate): Record<string, string> {
  return { sent: t("服务器已受理", "Accepted by server"), failed: t("投递失败", "Failed"),
    queued: t("待投递", "Queued"), sending: t("投递中", "Sending"), paused: t("已暂停", "Paused"),
    uncertain: t("结果待核实", "Unconfirmed"), cancelled: t("已取消", "Cancelled") };
}

function FollowUp({ row, refresh, t }: { row: SubmissionDelivery; refresh: Actions["onRefresh"]; t: Translate }) {
  const [edit, setEdit] = useState<{ note: string; date: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  if (!edit) return <>
    {row.note && <p>{row.note}</p>}
    {row.nextDate && <p>{t("下次跟进", "Next follow-up")} · {row.nextDate}</p>}
    <button className="mini-action" onClick={() => { setError(""); setEdit({ note: row.note, date: row.nextDate }); }}>{t("记录跟进", "Follow up")}</button>
  </>;
  return <form className="sub-editor-form" onSubmit={async (event) => {
    event.preventDefault();
    if (saving) return;
    setSaving(true); setError("");
    try { await submissionApi.followUp(row.id, edit.note, edit.date); await refresh(); setEdit(null); }
    catch { setError(t("跟进保存或刷新失败，请重试。", "Could not save or refresh this follow-up. Try again.")); }
    finally { setSaving(false); }
  }}>
    <label>{t("跟进备注", "Notes")}<textarea className="input" value={edit.note} disabled={saving} onChange={(e) => setEdit({ ...edit, note: e.target.value })} /></label>
    <label>{t("下次跟进", "Next follow-up")}<input className="input" type="date" value={edit.date} disabled={saving} onChange={(e) => setEdit({ ...edit, date: e.target.value })} /></label>
    <div className="sub-row-actions"><button className="btn primary" disabled={saving}>{t("保存跟进", "Save follow-up")}</button>
      <button type="button" className="btn ghost" disabled={saving} onClick={() => setEdit(null)}>{t("取消", "Cancel")}</button></div>
    {error && <p role="alert">{error}</p>}
  </form>;
}

function BatchHistory({ rows, visible, ...actions }: Actions & { rows: SubmissionDelivery[]; visible: SubmissionDelivery[] }) {
  const { lang } = useI18n();
  const zh = lang.startsWith("zh");
  const t: Translate = (cn, en) => zh ? cn : en;
  const [expanded, setExpanded] = useState(false);
  const [selected, setSelected] = useState<number[]>([]);
  const [snapshot, setSnapshot] = useState<SubmissionSnapshot | null>(null);
  const [showOriginal, setShowOriginal] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [confirmCancel, setConfirmCancel] = useState(false);
  const first = rows[0];
  const status = labels(t);
  const counts = new Map<string, number>();
  for (const row of rows) counts.set(row.status, (counts.get(row.status) ?? 0) + 1);
  const paused = rows.find((d) => d.status === "paused");
  const failures = visible.filter((d) => d.status === "failed" && d.hasSnapshot);
  const chosen = failures.filter((d) => selected.includes(d.id)).map((d) => d.id);
  const listOpen = expanded || visible.length === 1;
  const act = async (work: () => Promise<void>) => {
    if (busy) return;
    setBusy(true); setError("");
    try { await work(); }
    catch (cause) { setError(cause instanceof Error ? cause.message : String(cause)); }
    finally { setBusy(false); }
  };
  const stamp = (date: number) => new Date(date * 1000).toLocaleString(lang);
  return <li className="sub-record-card sub-batch">
    <header className="sub-record-top">
      <div><h3>{first.title}</h3><p className="sub-muted">{first.subject} · {stamp(first.createdAt)}</p>
        {first.sender && <p className="sub-muted">{t("发件邮箱", "Sender")} · {first.sender}</p>}</div>
      <strong>{rows.length} {t("位收件人", "recipients")}</strong>
    </header>
    <div className="sub-batch-counts">{Array.from(counts, ([value, count]) =>
      <span data-status={value} key={value}>{status[value] ?? value} {count}</span>)}</div>
    {first.hasSnapshot ? <button type="button" className="mini-action" aria-expanded={showOriginal} disabled={busy}
      onClick={() => void act(async () => {
        if (!showOriginal && !snapshot) setSnapshot(await submissionBatches.snapshot(first.batchId));
        setShowOriginal(!showOriginal);
      })}>{showOriginal ? t("收起投递原文", "Hide original") : t("查看投递原文和附件", "View original message and attachments")}</button> :
      <small className="sub-muted">{t("旧版记录仅保存主题和收件信息。", "Legacy records contain the subject and recipients.")}</small>}
    {showOriginal && (snapshot ? <section className="sub-batch-original">
      <strong>{snapshot.subject}</strong><p>{snapshot.sender}</p><pre>{snapshot.body}</pre>
      <h4>{t("原始附件", "Original attachments")} ({snapshot.attachments.length})</h4>
      <ul>{snapshot.attachments.map((file) => <li key={file.id}>{file.name} · {new Intl.NumberFormat(lang).format(file.size)} B</li>)}</ul>
    </section> : <p>{t("此记录的原文无法读取。", "Original message unavailable.")}</p>)}
    {paused && <div className="sub-paused-actions">
      <p>{paused.detail || t("待发邮件已暂停，可继续发送剩余邮件。", "The remaining messages are paused.")}</p>
      <div className="sub-row-actions"><button type="button" className="btn primary" disabled={busy || !actions.canResume || !!actions.activeBatchId}
        onClick={() => actions.onResumeBatch(first.batchId)}>{t("继续剩余投递", "Resume remaining deliveries")} ({counts.get("paused")})</button>
        {confirmCancel ? <><button type="button" className="btn ghost" disabled={busy} onClick={() => void act(async () => {
          await submissionBatches.cancel(first.batchId); setConfirmCancel(false); await actions.onRefresh();
        })}>{t("确认取消剩余邮件", "Confirm cancellation")}</button><button className="mini-action" disabled={busy}
          onClick={() => setConfirmCancel(false)}>{t("返回", "Back")}</button></> :
          <button type="button" className="btn ghost" disabled={busy || !!actions.activeBatchId}
            onClick={() => setConfirmCancel(true)}>{t("取消剩余投递", "Cancel remaining deliveries")}</button>}</div>
    </div>}
    {visible.length > 1 && <button className="mini-action" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      {expanded ? t("收起收件人", "Hide recipients") : t("查看收件人", "View recipients")} ({visible.length})</button>}
    {listOpen && <>
      {!!failures.length && <div className="sub-row-actions">
        <label className="sub-check"><input type="checkbox" checked={chosen.length === failures.length} disabled={busy}
          onChange={(e) => setSelected(e.target.checked ? failures.map((d) => d.id) : [])} />{t("全选当前失败收件人", "Select all visible failures")}</label>
        <button type="button" className="btn ghost" disabled={!chosen.length || busy}
          onClick={() => void act(() => actions.onRetryBatch(first.batchId, chosen))}>{t("创建重投稿", "Prepare retry draft")} ({chosen.length})</button>
      </div>}
      <ul className="sub-batch-rows">{visible.map((d) => <li key={d.id}>
        <div className="sub-record-top"><div><strong>{d.recipientName}</strong> · {d.recipientEmail}</div>
          <strong className="sub-delivery-status" data-status={d.status}>{status[d.status] ?? d.status}</strong></div>
        {d.acceptedAt != null && <small>{t("服务器受理时间", "Accepted by server at")} · {stamp(d.acceptedAt)}</small>}
        {d.detail && d.status !== "paused" && <p>{d.detail}</p>}
        {d.status === "uncertain" && <p>{t("再次投递前，请在发件邮箱核实这封邮件是否已被接收。", "Check your sending account before retrying this message.")}</p>}
        {d.status === "failed" && d.hasSnapshot ?
          <label className="sub-check"><input type="checkbox" checked={selected.includes(d.id)} disabled={busy} onChange={(e) =>
            setSelected(e.target.checked ? [...selected, d.id] : selected.filter((id) => id !== d.id))} />{t("选择重投", "Select for retry")} · {d.recipientEmail}</label> :
          (d.status === "failed" || d.status === "cancelled") && <button type="button" className="mini-action" disabled={busy}
            onClick={() => void act(() => actions.onRetryDraft(d.id))}>{t("为此收件人创建重投稿", "Prepare a new draft for this recipient")}</button>}
        <FollowUp row={d} refresh={actions.onRefresh} t={t} />
      </li>)}</ul>
    </>}
    {error && <p role="alert">{error}</p>}
  </li>;
}

export function SubmissionHistory({ deliveries, ...actions }: Actions & { deliveries: SubmissionDelivery[] }) {
  const zh = useI18n().lang.startsWith("zh");
  const t: Translate = (cn, en) => zh ? cn : en;
  const [filter, setFilter] = useState("");
  const [due, setDue] = useState("");
  const [q, setQ] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const today = localDate(new Date());
  const query = q.trim().toLowerCase();
  const matches = (d: SubmissionDelivery) =>
    (!filter || d.status === filter) && (!due || (due === "today" ? d.nextDate === today : !!d.nextDate && d.nextDate < today)) &&
    [d.title, d.subject, d.recipientEmail, d.recipientName, d.note, d.sender ?? ""].some((value) => value.toLowerCase().includes(query));
  const grouped = new Map<string, SubmissionDelivery[]>();
  for (const row of deliveries) {
    const key = row.batchId || "legacy-" + row.id;
    const rows = grouped.get(key);
    if (rows) rows.push(row); else grouped.set(key, [row]);
  }
  const batches = Array.from(grouped, ([id, rows]) => ({ id, rows, visible: rows.filter(matches) })).filter((g) => g.visible.length);
  return <section className="sub-records">
    <div className="sub-record-toolbar"><input className="input" type="search" value={q} onChange={(e) => setQ(e.target.value)}
      aria-label={t("搜索投递记录", "Search deliveries")} placeholder={t("搜索稿件、编辑或邮箱", "Search manuscripts, editors or emails")} />
      <select className="input" aria-label={t("投递状态", "Delivery status")} value={filter} onChange={(e) => setFilter(e.target.value)}>
        <option value="">{t("全部状态", "All statuses")}</option>{Object.entries(labels(t)).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
      </select>
      <select className="input" aria-label={t("跟进日期", "Follow-up date")} value={due} onChange={(e) => setDue(e.target.value)}>
        <option value="">{t("全部跟进日期", "All follow-up dates")}</option><option value="today">{t("今日跟进", "Due today")}</option>
        <option value="overdue">{t("已逾期", "Overdue")}</option>
      </select>
      <button className="btn ghost" disabled={busy} onClick={async () => {
        setBusy(true); setNotice("");
        try { await actions.onRefresh(); } catch { setNotice(t("刷新失败，请重试。", "Could not refresh.")); } finally { setBusy(false); }
      }}>{t("刷新", "Refresh")}</button>
    </div>
    {(query || filter || due) && <div className="sub-filter-summary"><span>{t("匹配投递", "Matching deliveries")} · {batches.reduce((sum,b) => sum + b.visible.length,0)} / {deliveries.length}</span>
      <button type="button" className="mini-action" onClick={() => { setQ(""); setFilter(""); setDue(""); }}>{t("清除筛选", "Clear filters")}</button></div>}
    {notice && <p role="status">{notice}</p>}
    {!batches.length && (deliveries.length ? <p className="sub-muted">{t("没有符合条件的投递记录。", "No matching deliveries.")}</p> :
      <p className="sub-muted">{t("确认发送后，可以在这里查看每批稿件和每位编辑的投递结果。", "Each submission and its individual delivery results will appear here.")}</p>)}
    <ul className="sub-record-list">{batches.map(({ id, rows, visible }) =>
      <BatchHistory key={id} rows={rows} visible={visible} {...actions} />)}</ul>
  </section>;
}
