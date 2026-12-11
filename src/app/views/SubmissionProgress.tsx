import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { type SubmissionDelivery } from "../../services/submission";
import { submissionBatches } from "../../services/submissionBatches";
import { useI18n } from "../i18n";

export function SubmissionProgress({ batchId, total, onFinished }: { batchId: string; total: number; onFinished?: () => void }) {
  const zh = useI18n().lang.startsWith("zh");
  const [rows, setRows] = useState<SubmissionDelivery[]>([]);
  const [registered, setRegistered] = useState(false);
  const [requested, setRequested] = useState<"pause" | "cancel" | null>(null);
  const [error, setError] = useState("");
  const [refreshFailed, setRefreshFailed] = useState(false);
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      if (!alive) return;
      let owner: string | null;
      try {
        owner = await invoke<string | null>("submission_active_batch");
      } catch {
        if (!alive) return;
        setRegistered(false);
        setRefreshFailed(true);
        timer = setTimeout(() => void poll(), 1000);
        return;
      }
      if (!alive) return;
      setRegistered(owner === batchId);
      if (onFinished && owner !== batchId) {
        onFinished();
        return;
      }
      if (owner === batchId) {
        try {
          const records = await invoke<SubmissionDelivery[]>("submission_batch_progress", { batchId });
          if (!alive) return;
          setRows(records);
          setRefreshFailed(false);
        } catch {
          if (alive) setRefreshFailed(true);
        }
      }
      if (alive) timer = setTimeout(() => void poll(), 1000);
    };
    void poll();
    return () => { alive = false; clearTimeout(timer); };
  }, [batchId, onFinished]);
  const labels: Record<string, string> = zh ?
    { queued: "等待中", sending: "发送中", sent: "服务器已受理", failed: "失败", uncertain: "待核实", cancelled: "已取消", paused: "已暂停" } :
    { queued: "Queued", sending: "Sending", sent: "Accepted by server", failed: "Failed", uncertain: "Unconfirmed", cancelled: "Cancelled", paused: "Paused" };
  const finished = rows.filter((r) => ["sent", "failed", "uncertain", "cancelled"].includes(r.status)).length;
  const control = async (action: "pause" | "cancel") => {
    setRequested(action);
    setError("");
    try { await submissionBatches[action](batchId); }
    catch (cause) { setRequested(null); setError(String(cause)); }
  };
  return <div className="sub-progress"><div className="sub-heading">
    <span role="status">{zh ? "投递进度" : "Delivery progress"} {finished} / {total || rows.length}</span>
    <div className="sub-row-actions"><button type="button" className="mini-action" onClick={() => void control("pause")} disabled={!!requested || !registered}>
      {requested === "pause" ? (zh ? "正在暂停…" : "Pausing…") : (zh ? "暂停剩余投递" : "Pause remaining deliveries")}</button>
    <button type="button" className="mini-action" onClick={() => void control("cancel")} disabled={!!requested || !registered}>
      {requested === "cancel" ? (zh ? "正在停止…" : "Stopping…") : (zh ? "停止剩余投递" : "Stop remaining deliveries")}</button></div></div>
    <progress max={total || rows.length || 1} value={finished} aria-label={zh ? "投递进度" : "Delivery progress"} />
    {refreshFailed && <small>{zh ? "暂时无法读取进度，正在重试。" : "Refreshing delivery status…"}</small>}
    {rows.length > 0 && <ul>{rows.map((r) => <li key={r.id}><span>{r.recipientEmail}</span><small>{labels[r.status] ?? r.status}</small></li>)}</ul>}
    {error && <p role="alert">{error}</p>}
  </div>;
}
